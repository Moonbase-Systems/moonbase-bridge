use std::io::Cursor;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::NoAudioSessions;
use crate::audio_live::AudioReader;
use crate::list::NoDevices;

/// A WAV file of 16 bit PCM, with a chunk before the samples that a reader must skip.
fn wav(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    let mut file = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    file.extend(16_u32.to_le_bytes());
    file.extend(1_u16.to_le_bytes());
    file.extend(channels.to_le_bytes());
    file.extend(rate.to_le_bytes());
    file.extend((rate * u32::from(channels) * 2).to_le_bytes());
    file.extend((channels * 2).to_le_bytes());
    file.extend(16_u16.to_le_bytes());
    file.extend(b"LIST\x03\0\0\0abc\0data");
    file.extend(u32::try_from(data.len()).expect("small").to_le_bytes());
    file.extend(data);
    file
}

/// Sample `n` of a test microphone holds the number of its 10 ms block.
fn blocks(frames: usize) -> Vec<i16> {
    (0..frames)
        .map(|frame| i16::try_from(frame / 480).expect("short"))
        .collect()
}

fn manifest() -> serde_json::Value {
    json!({
        "schema": 1, "durationSeconds": 2, "fps": 25, "people": [],
        "cameras": [ { "file": "kamery/a.mp4", "width": 64, "height": 36 } ],
        "microphones": [ { "file": "mikrofony/m1.wav" }, { "file": "mikrofony/m2.wav" } ],
    })
}

/// A pack of 2 s. The camera file is empty: only `ffmpeg` reads it.
fn pack(manifest: &serde_json::Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("dir");
    fs::create_dir_all(dir.path().join("kamery")).expect("dir");
    fs::create_dir_all(dir.path().join("mikrofony")).expect("dir");
    fs::write(dir.path().join("kamery/a.mp4"), "").expect("camera");
    for name in ["m1", "m2"] {
        let file = wav(1, 48_000, &blocks(96_000));
        fs::write(dir.path().join(format!("mikrofony/{name}.wav")), file).expect("wav");
    }
    fs::write(dir.path().join(PACK_FILE), manifest.to_string()).expect("manifest");
    dir
}

fn studio() -> (tempfile::TempDir, SimulatedStudio) {
    let dir = pack(&manifest());
    let studio = SimulatedStudio::load(dir.path()).expect("pack");
    (dir, studio)
}

#[test]
fn devices_have_the_path_of_the_pack_as_their_id() {
    let (_dir, studio) = studio();
    let mut backend = SimulatedDevices::new(Box::new(NoDevices), &studio);
    let devices = backend.list().expect("list");
    let seen: Vec<_> = devices
        .iter()
        .map(|device| (device.kind, device.id.0.as_str(), device.name.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            (DeviceKind::Camera, "sim:kamery/a.mp4", "Symulacja: a"),
            (DeviceKind::AudioInput, "sim:mikrofony/m1.wav", "Symulacja: m1"),
            (DeviceKind::AudioInput, "sim:mikrofony/m2.wav", "Symulacja: m2"),
        ]
    );
    let mode = devices[0].video.expect("mode");
    assert_eq!((mode.width, mode.height, mode.frame_rate), (64, 36, Some(25.0)));
}

#[test]
fn pictures_join_late_and_wrap() {
    let (_dir, studio) = studio();
    let start = studio.start_ns();
    assert_eq!(studio.video_frames(), 50);
    assert_eq!(studio.next_video_frame(start), (0, 0));
    // Between two pictures the next one is the first that is due.
    assert_eq!(studio.next_video_frame(start + 41_000_000), (0, 2));
    assert_eq!(studio.next_video_frame(start + 1_000_000_000), (0, 25));
    assert_eq!(studio.next_video_frame(start + 1_990_000_000), (1, 0));
    assert_eq!(studio.next_video_frame(start + 4_500_000_000), (2, 13));
    assert_eq!(studio.video_due_ns(2, 13), start + 4_520_000_000);
}

#[test]
fn sound_and_pictures_share_one_timeline() {
    let (_dir, studio) = studio();
    let start = studio.start_ns();
    assert_eq!(studio.audio_frames(), 96_000);
    assert_eq!(studio.audio_frame_at(start + 3_000_000_000), 144_000);
    assert_eq!(studio.audio_due_ns(144_000), start + 3_000_000_000);
    // The same moment is half way through the pack for both.
    let (round, picture) = studio.next_video_frame(start + 3_000_000_000);
    assert_eq!((round, picture), (1, 25));
    assert_eq!(studio.video_due_ns(round, picture), studio.audio_due_ns(144_000));
}

#[test]
fn a_wav_header_is_read_past_other_chunks() {
    let file = wav(2, 48_000, &[1, 2, 3, 4, 5]);
    let info = read_wav_header(&mut Cursor::new(&file)).expect("wav");
    // Half a frame at the end is left out.
    assert_eq!((info.channels, info.frames), (2, 2));
    assert_eq!(info.data_offset, file.len() as u64 - 10);
}

#[test]
fn other_wav_files_are_refused() {
    for file in [
        wav(1, 44_100, &[0]),
        wav(6, 48_000, &[0]),
        b"RIFF\0\0\0\0AVI ".to_vec(),
        b"RIFF\0\0\0\0WAVE".to_vec(),
    ] {
        assert!(read_wav_header(&mut Cursor::new(file)).is_err());
    }
}

#[test]
fn a_wrong_pack_names_its_fault() {
    let fault = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut value = manifest();
        change(&mut value);
        let dir = pack(&value);
        SimulatedStudio::load(dir.path()).expect_err("refused").to_string()
    };
    assert!(fault(&|v| v["schema"] = json!(2)).contains("schema"));
    assert!(fault(&|v| v["durationSeconds"] = json!(0)).contains("durationSeconds"));
    assert!(fault(&|v| v["fps"] = json!(29.97)).contains("fps"));
    assert!(fault(&|v| v["cameras"][0]["width"] = json!(63)).contains("width"));
    assert!(fault(&|v| v["cameras"][0]["file"] = json!("kamery/b.mp4")).contains("no file"));
    assert!(fault(&|v| v["cameras"][0]["file"] = json!("../a.mp4")).contains("inside the pack"));
    assert!(fault(&|v| v["microphones"][1]["file"] = json!("mikrofony/m1.wav")).contains("twice"));
    assert!(fault(&|v| v["microphones"][0]["file"] = json!("kamery/a.mp4")).contains("a.mp4"));
    let empty = tempfile::tempdir().expect("dir");
    assert!(SimulatedStudio::load(empty.path()).is_err());
    fs::write(empty.path().join(PACK_FILE), "{").expect("file");
    let error = SimulatedStudio::load(empty.path()).expect_err("json").to_string();
    assert!(error.contains("not JSON"), "{error}");
}

/// The 10 ms block each sample of `reader` holds, and the block the timeline was at.
fn heard(reader: &mut AudioReader) -> (Vec<i16>, u64) {
    let mut samples = vec![0.0; reader.available_frames()];
    let frames = reader.read(&mut samples);
    #[expect(clippy::cast_possible_truncation, reason = "a sample came from an i16")]
    let blocks = samples[..frames]
        .iter()
        .map(|sample| (sample * 32768.0) as i16)
        .collect();
    (blocks, reader.last_packet_end_ns().expect("stamped"))
}

#[test]
fn a_microphone_opened_late_joins_the_timeline_and_wraps() {
    let (_dir, mut studio) = studio();
    // As if Bridge had started 1.8 s ago: the pack wraps 200 ms from now. The clock starts with
    // the process, so it may have to grow that old first.
    while MediaClock::now_ns() < 1_800_000_000 {
        thread::sleep(Duration::from_millis(50));
    }
    studio.start_ns = MediaClock::now_ns() - 1_800_000_000;
    let studio = Arc::new(studio);
    let microphones = SimulatedMicrophones::new(Arc::clone(&studio), Box::new(NoAudioSessions));
    let open = |name: &str| {
        let (sink, live) = AudioSink::new();
        let key = AudioKey::Input {
            endpoint: format!("sim:mikrofony/{name}.wav"),
        };
        let session = microphones.open(&key, sink).expect("opens");
        (session, live.take_reader().expect("reader"), live)
    };
    let (_first, mut one, _one_live) = open("m1");
    thread::sleep(Duration::from_millis(100));
    let (_second, mut two, live) = open("m2");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(*live.status.borrow(), LiveStatus::Live);
    for reader in [&mut one, &mut two] {
        let (blocks, end_ns) = heard(reader);
        // The newest sample is the one of the time its packet is stamped with, modulo the pack.
        let position = (end_ns - studio.start_ns() - 1_000_000) % studio.duration_ns();
        let expected = i64::try_from(position / 10_000_000).expect("small");
        assert!(
            (i64::from(*blocks.last().expect("sound")) - expected).abs() <= 1,
            "{blocks:?} {expected}"
        );
        // The wrap: the last block of the pack, then the first.
        assert!(blocks.windows(2).any(|pair| pair == [199, 0]), "no wrap");
    }
}

#[test]
fn other_devices_are_opened_by_the_inner_factory() {
    let (_dir, studio) = studio();
    let microphones = SimulatedMicrophones::new(Arc::new(studio), Box::new(NoAudioSessions));
    for (endpoint, part) in [("real", "cannot"), ("sim:mikrofony/none.wav", "no microphone")] {
        let key = AudioKey::Input {
            endpoint: endpoint.to_owned(),
        };
        let error = microphones.open(&key, AudioSink::new().0).err().expect("refused");
        assert!(error.message.contains(part), "{}", error.message);
    }
}
