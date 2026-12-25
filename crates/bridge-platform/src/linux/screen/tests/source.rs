//! A `PipeWire` video source for the capture to read, and the tests that need a daemon.
//!
//! They run only with `BRIDGE_PIPEWIRE_TEST` set, against a `PipeWire` and `WirePlumber` that may
//! be private to the test: `BRIDGE_PIPEWIRE_TEST=1 cargo nextest run -p bridge-platform
//! --run-ignored only -E 'test(pipewire)'`.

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
}

impl Picture {
    /// Rows are padded, as compositors pad them.
    fn stride(self) -> usize {
        self.width as usize * 4 + 64
    }
}

/// Red, green, blue of the left and the right half.
const LEFT: [u8; 3] = [200, 120, 30];
const RIGHT: [u8; 3] = [10, 220, 90];

enum Command {
    Change(Picture),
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

fn fill(stream: &pw::stream::Stream, picture: Picture) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let Some(data) = buffer.datas_mut().first_mut() else {
        return;
    };
    let size = picture.stride() * picture.height as usize;
    let Some(bytes) = data.data().filter(|bytes| bytes.len() >= size) else {
        return;
    };
    let swap = picture.format == VideoFormat::BGRx;
    for row in bytes[..size].chunks_mut(picture.stride()) {
        row.fill(0xab);
        for (x, pixel) in row[..picture.width as usize * 4].chunks_mut(4).enumerate() {
            let [red, green, blue] = if x < picture.width as usize / 2 { LEFT } else { RIGHT };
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
                let buffers = buffers_of(current.get());
                stream.update_params(&mut [Pod::from_bytes(&buffers).unwrap()]).unwrap();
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
    wait_until(|| {
        assert!(
            !matches!(*source.status.borrow(), LiveStatus::Failed(_)),
            "{:?}",
            *source.status.borrow()
        );
        source
            .frames
            .borrow()
            .as_ref()
            .is_some_and(|frame| (frame.width, frame.height) == (picture.width, picture.height))
    });
    let frame = source.frames.borrow().clone().unwrap();
    let FramePixels::Cpu { data, planes, .. } = &frame.pixels else {
        panic!("not in memory");
    };
    assert_eq!(planes[0].stride, picture.width as usize * 4);
    assert_eq!(data.len(), (picture.width * picture.height) as usize * 4);
    for (index, pixel) in data.chunks(4).enumerate() {
        let left = index % (picture.width as usize) < picture.width as usize / 2;
        let [red, green, blue] = if left { LEFT } else { RIGHT };
        assert_eq!(pixel, [blue, green, red, 255], "pixel {index}");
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
    };
    source.change(second);
    expect(&live, second);
    drop(session);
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
