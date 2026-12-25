//! A `PipeWire` video source for the capture to read, and the tests that need a daemon.
//!
//! They run only with `BRIDGE_PIPEWIRE_TEST` set, against a `PipeWire` and `WirePlumber` that may
//! be private to the test: `just pw-test` starts such a pair and runs them.

#![allow(unsafe_code, reason = "the test source writes the metadata pipewire-rs only reads")]

use std::cell::Cell;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use bridge_contract::source_error_code;
use pipewire as pw;
use pw::spa::param::ParamType;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Property, Value};
use pw::spa::utils::{Direction, Fraction, Id, Rectangle, SpaTypes};
use pw::stream::{StreamFlags, StreamState};

use super::*;
use crate::FramePixels;

/// What the source sends: a size and a channel order.
#[derive(Debug, Clone, Copy)]
struct Picture {
    width: u32,
    height: u32,
    format: VideoFormat,
    /// `SPA_META_VideoCrop` of every buffer: x, y, width and height.
    crop: Option<(i32, i32, u32, u32)>,
}

impl Picture {
    /// Rows are padded, as compositors pad them.
    fn stride(self) -> usize {
        self.width as usize * 4 + 64
    }
}

/// Red, green and blue of the pixel at `x, y`. They differ along both axes, so a picture cut at
/// the wrong place does not pass.
fn colour(x: u32, y: u32) -> [u8; 3] {
    let low = |value: u32| value.to_le_bytes()[0];
    [200, low(x), low(y)]
}

enum Command {
    Change(Picture),
    /// Only the metadata changes: no new format.
    Crop(Option<(i32, i32, u32, u32)>),
    Stop,
}

struct VideoSource {
    node: u32,
    commands: pw::channel::Sender<Command>,
    thread: Option<thread::JoinHandle<()>>,
}

impl VideoSource {
    fn start(picture: Picture) -> Self {
        let (commands, receiver) = pw::channel::channel();
        let (ready, node) = mpsc::channel();
        let thread = thread::spawn(move || produce(picture, receiver, ready));
        let node = node.recv_timeout(Duration::from_secs(5)).expect("the source node");
        Self {
            node,
            commands,
            thread: Some(thread),
        }
    }

    fn change(&self, picture: Picture) {
        assert!(self.commands.send(Command::Change(picture)).is_ok());
    }

    fn crop(&self, crop: Option<(i32, i32, u32, u32)>) {
        assert!(self.commands.send(Command::Crop(crop)).is_ok());
    }

    fn stop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

impl Drop for VideoSource {
    fn drop(&mut self) {
        self.stop();
    }
}

fn pod(object: Object) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object))
        .unwrap()
        .0
        .into_inner()
}

fn format_of(picture: Picture) -> Vec<u8> {
    let id = |key: FormatProperties, value: u32| Property::new(key.as_raw(), Value::Id(Id(value)));
    pod(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: vec![
            id(FormatProperties::MediaType, MediaType::Video.as_raw()),
            id(FormatProperties::MediaSubtype, MediaSubtype::Raw.as_raw()),
            id(FormatProperties::VideoFormat, picture.format.as_raw()),
            Property::new(
                FormatProperties::VideoSize.as_raw(),
                Value::Rectangle(Rectangle {
                    width: picture.width,
                    height: picture.height,
                }),
            ),
            Property::new(
                FormatProperties::VideoFramerate.as_raw(),
                Value::Fraction(Fraction { num: 30, denom: 1 }),
            ),
        ],
    })
}

fn buffers_of(picture: Picture) -> Vec<u8> {
    let int = |key: u32, value: usize| Property::new(key, Value::Int(i32::try_from(value).unwrap()));
    pod(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            int(pw::spa::sys::SPA_PARAM_BUFFERS_buffers, 4),
            int(pw::spa::sys::SPA_PARAM_BUFFERS_blocks, 1),
            int(
                pw::spa::sys::SPA_PARAM_BUFFERS_size,
                picture.stride() * picture.height as usize,
            ),
            int(pw::spa::sys::SPA_PARAM_BUFFERS_stride, picture.stride()),
        ],
    })
}

fn crop_meta() -> Vec<u8> {
    let size = size_of::<pw::spa::sys::spa_meta_region>();
    pod(Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                pw::spa::sys::SPA_PARAM_META_type,
                Value::Id(Id(pw::spa::sys::SPA_META_VideoCrop)),
            ),
            Property::new(
                pw::spa::sys::SPA_PARAM_META_size,
                Value::Int(i32::try_from(size).unwrap()),
            ),
        ],
    })
}

/// Writes the crop region into the metadata of `buffer`. Zeros mean none.
///
/// # Safety
///
/// `buffer` is a dequeued buffer of the stream that has not been queued again.
unsafe fn write_crop(buffer: *mut pw::sys::pw_buffer, crop: Option<(i32, i32, u32, u32)>) {
    let (x, y, width, height) = crop.unwrap_or_default();
    // SAFETY: the caller owns the buffer, and `PipeWire` returns either a null pointer or a
    // pointer to metadata of at least the size asked for.
    unsafe {
        let meta = pw::spa::sys::spa_buffer_find_meta_data(
            (*buffer).buffer,
            pw::spa::sys::SPA_META_VideoCrop,
            size_of::<pw::spa::sys::spa_meta_region>(),
        )
        .cast::<pw::spa::sys::spa_meta_region>();
        if let Some(meta) = meta.as_mut() {
            meta.region.position.x = x;
            meta.region.position.y = y;
            meta.region.size.width = width;
            meta.region.size.height = height;
        }
    }
}

fn fill(stream: &pw::stream::Stream, picture: Picture) {
    // SAFETY: the buffer is queued again below, on every path.
    let raw = unsafe { stream.dequeue_raw_buffer() };
    if raw.is_null() {
        return;
    }
    // SAFETY: `raw` was just dequeued and is not queued yet.
    unsafe {
        write_crop(raw, picture.crop);
        paint(raw, picture);
        stream.queue_raw_buffer(raw);
    }
}

/// # Safety
///
/// As [`write_crop`].
unsafe fn paint(buffer: *mut pw::sys::pw_buffer, picture: Picture) {
    // SAFETY: a dequeued buffer has a `spa_buffer` with `n_datas` planes, and `Data` is a
    // transparent wrapper of `spa_data`.
    let data = unsafe {
        let spa = (*buffer).buffer;
        if (*spa).n_datas == 0 {
            return;
        }
        &mut *(*spa).datas.cast::<pw::spa::buffer::Data>()
    };
    let size = picture.stride() * picture.height as usize;
    let Some(bytes) = data.data().filter(|bytes| bytes.len() >= size) else {
        return;
    };
    let swap = picture.format == VideoFormat::BGRx;
    for (y, row) in (0_u32..).zip(bytes[..size].chunks_mut(picture.stride())) {
        row.fill(0xab);
        for (x, pixel) in (0_u32..).zip(row[..picture.width as usize * 4].chunks_mut(4)) {
            let [red, green, blue] = colour(x, y);
            let ordered = if swap { [blue, green, red] } else { [red, green, blue] };
            pixel[..3].copy_from_slice(&ordered);
            pixel[3] = 0;
        }
    }
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.size_mut() = u32::try_from(size).unwrap();
    *chunk.stride_mut() = i32::try_from(picture.stride()).unwrap();
}

/// The thread of the source. It drives the graph itself.
fn produce(picture: Picture, commands: pw::channel::Receiver<Command>, ready: mpsc::Sender<u32>) {
    pw::init();
    let main_loop = pw::main_loop::MainLoopRc::new(None).unwrap();
    let context = pw::context::ContextRc::new(&main_loop, None).unwrap();
    let core = context.connect_rc(None).unwrap();
    let stream = pw::stream::StreamRc::new(
        core,
        "bridge-test-source",
        pw::properties::properties! {
            *pw::keys::MEDIA_CLASS => "Video/Source",
        },
    )
    .unwrap();
    let current = Rc::new(Cell::new(picture));
    let streaming = Rc::new(Cell::new(false));
    let _listener = stream
        .add_local_listener::<()>()
        .state_changed({
            let streaming = Rc::clone(&streaming);
            move |stream, (), _, new| {
                streaming.set(new == StreamState::Streaming);
                if new == StreamState::Paused {
                    let _ = ready.send(stream.node_id());
                }
            }
        })
        .param_changed({
            let current = Rc::clone(&current);
            move |stream, (), id, param| {
                let Some(param) = param.filter(|_| id == ParamType::Format.as_raw()) else {
                    return;
                };
                let mut info = VideoInfoRaw::new();
                info.parse(param).unwrap();
                let (buffers, crop) = (buffers_of(current.get()), crop_meta());
                let mut params = [Pod::from_bytes(&buffers).unwrap(), Pod::from_bytes(&crop).unwrap()];
                stream.update_params(&mut params).unwrap();
            }
        })
        .process({
            let current = Rc::clone(&current);
            move |stream, ()| fill(stream, current.get())
        })
        .register()
        .unwrap();
    let offer = format_of(picture);
    stream
        .connect(
            Direction::Output,
            None,
            StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS,
            &mut [Pod::from_bytes(&offer).unwrap()],
        )
        .unwrap();
    let timer = main_loop.loop_().add_timer({
        let stream = stream.clone();
        move |_| {
            if streaming.get() {
                let _ = stream.trigger_process();
            }
        }
    });
    let interval = Duration::from_millis(33);
    timer
        .update_timer(Some(interval), Some(interval))
        .into_result()
        .unwrap();
    let _commands = commands.attach(main_loop.loop_(), {
        let main_loop = main_loop.clone();
        let stream = stream.clone();
        move |command| match command {
            Command::Change(picture) => {
                current.set(picture);
                let offer = format_of(picture);
                stream.update_params(&mut [Pod::from_bytes(&offer).unwrap()]).unwrap();
            }
            Command::Crop(crop) => current.set(Picture { crop, ..current.get() }),
            Command::Stop => main_loop.quit(),
        }
    });
    main_loop.run();
}

fn enabled() -> bool {
    std::env::var_os("BRIDGE_PIPEWIRE_TEST").is_some()
}

/// Waits for a frame of `picture` and checks every pixel.
fn expect(source: &LiveSource, picture: Picture) {
    expect_region(source, picture, (0, 0, picture.width, picture.height));
}

/// Waits for a frame that shows the region `x, y, width, height` of `picture`.
fn expect_region(source: &LiveSource, picture: Picture, (x, y, width, height): (u32, u32, u32, u32)) {
    wait_until(|| {
        assert!(
            !matches!(*source.status.borrow(), LiveStatus::Failed(_)),
            "{:?}",
            *source.status.borrow()
        );
        source.frames.borrow().as_ref().is_some_and(|frame| {
            let FramePixels::Cpu { data, .. } = &frame.pixels else {
                return false;
            };
            // The first colour tells two regions of one size apart.
            let [red, green, blue] = colour(x, y);
            (frame.width, frame.height) == (width, height) && data[..3] == [blue, green, red]
        })
    });
    let frame = source.frames.borrow().clone().unwrap();
    let FramePixels::Cpu { data, planes, .. } = &frame.pixels else {
        panic!("not in memory");
    };
    assert_eq!(planes[0].stride, width as usize * 4);
    assert_eq!(data.len(), (width * height) as usize * 4);
    for (index, pixel) in (0_u32..).zip(data.chunks(4)) {
        let (column, row) = (index % width, index / width);
        let [red, green, blue] = colour(x + column, y + row);
        assert_eq!(pixel, [blue, green, red, 255], "pixel {column},{row} of {picture:?}");
    }
}

fn capture(source: &VideoSource) -> (Box<dyn Session>, LiveSource, FakePortal, Arc<TokenStore>) {
    let (broker, portal, tokens) = broker();
    portal.set_node(source.node);
    remember(&tokens, "portal:a");
    let (sink, live) = LiveSink::new();
    let session = open_with(&broker, "portal:a", true, &sink).unwrap();
    (session, live, portal, tokens)
}

const FIRST: Picture = Picture {
    width: 322,
    height: 182,
    format: VideoFormat::BGRx,
    crop: None,
};

#[test]
#[ignore = "needs PipeWire and BRIDGE_PIPEWIRE_TEST"]
fn pipewire_frames_keep_their_colours_across_a_change_of_size() {
    if !enabled() {
        return;
    }
    let source = VideoSource::start(FIRST);
    let (session, live, _, _) = capture(&source);
    expect(&live, FIRST);
    assert_eq!(*live.status.borrow(), LiveStatus::Live);
    // A preview that starts to watch gets a picture.
    let lease = live.lease_preview(160, 10);
    wait_until(|| live.latest_preview().is_some_and(|picture| picture.width == 160));
    drop(lease);
    let second = Picture {
        width: 640,
        height: 360,
        format: VideoFormat::RGBx,
        crop: None,
    };
    source.change(second);
    expect(&live, second);
    drop(session);
}

#[test]
#[ignore = "needs PipeWire and BRIDGE_PIPEWIRE_TEST"]
fn pipewire_frames_are_cut_to_the_crop_region_as_it_changes() {
    if !enabled() {
        return;
    }
    let first = Picture {
        crop: Some((10, 20, 200, 100)),
        ..FIRST
    };
    let source = VideoSource::start(first);
    let (_session, live, _, _) = capture(&source);
    expect_region(&live, first, (10, 20, 200, 100));
    // Moved, resized, to the far edge, outside and gone, all in one format.
    source.crop(Some((31, 7, 200, 100)));
    expect_region(&live, first, (31, 7, 200, 100));
    source.crop(Some((222, 82, 100, 100)));
    expect_region(&live, first, (222, 82, 100, 100));
    source.crop(Some((300, 100, 100, 100)));
    expect(&live, first);
    source.crop(Some((5, 5, 64, 48)));
    expect_region(&live, first, (5, 5, 64, 48));
    source.crop(None);
    expect(&live, first);
}

#[test]
#[ignore = "needs PipeWire and BRIDGE_PIPEWIRE_TEST"]
fn pipewire_source_that_goes_away_is_a_lost_device_and_keeps_the_token() {
    if !enabled() {
        return;
    }
    let mut source = VideoSource::start(FIRST);
    let (_session, live, portal, tokens) = capture(&source);
    expect(&live, FIRST);
    source.stop();
    assert_eq!(failure_of(&live), source_error_code::DEVICE_LOST);
    assert!(live.frames.borrow().is_none());
    assert!(tokens.get("portal:a").is_some());
    wait_until(|| portal.open_sessions() == 0);
}

/// The session manager of the private daemon, stopped until this is dropped, so that no policy
/// helps Bridge.
struct FrozenManager(String);

impl FrozenManager {
    /// `None` outside `tools/pw-test-env.sh`: the manager of a desktop is left alone.
    fn freeze() -> Option<Self> {
        std::env::var_os("BRIDGE_PIPEWIRE_PRIVATE")?;
        let manager = Self(std::env::var("BRIDGE_PIPEWIRE_MANAGER").expect("the manager of the private daemon"));
        manager.signal("-STOP");
        Some(manager)
    }

    fn signal(&self, signal: &str) {
        let sent = std::process::Command::new("kill").args([signal, &self.0]).status();
        assert!(sent.is_ok_and(|status| status.success()), "kill {signal}");
    }
}

impl Drop for FrozenManager {
    fn drop(&mut self) {
        self.signal("-CONT");
    }
}

#[test]
#[ignore = "needs PipeWire and BRIDGE_PIPEWIRE_TEST"]
fn pipewire_source_that_goes_away_is_noticed_without_the_session_manager() {
    if !enabled() {
        return;
    }
    let mut source = VideoSource::start(FIRST);
    let (_session, live, portal, tokens) = capture(&source);
    expect(&live, FIRST);
    let Some(_frozen) = FrozenManager::freeze() else {
        return;
    };
    source.stop();
    assert_eq!(failure_of(&live), source_error_code::DEVICE_LOST);
    assert!(live.frames.borrow().is_none());
    assert!(tokens.get("portal:a").is_some());
    wait_until(|| portal.open_sessions() == 0);
}

#[test]
#[ignore = "needs PipeWire and BRIDGE_PIPEWIRE_TEST"]
fn pipewire_stream_of_a_stopped_share_fails_and_forgets_the_token() {
    if !enabled() {
        return;
    }
    let source = VideoSource::start(FIRST);
    let (_session, live, portal, tokens) = capture(&source);
    expect(&live, FIRST);
    portal.stop_sharing(0);
    assert_eq!(failure_of(&live), source_error_code::PERMISSION_DENIED);
    assert!(tokens.get("portal:a").is_none());
    wait_until(|| portal.open_sessions() == 0);
}
