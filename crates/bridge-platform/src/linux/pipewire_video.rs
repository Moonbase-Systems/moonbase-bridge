//! The `PipeWire` input stream of one screen or window. Shared memory only: no `DMA-BUF` and no
//! `VideoModifier`, so mutter, `KWin` and the wlroots portal send memory.
//!
//! A still screen sends no frames, which is not an error: there is no timeout.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pipewire as pw;
use pw::spa::buffer::{ChunkFlags, DataType};
use pw::spa::param::ParamType;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{ChoiceValue, Object, Pod, Property, Value};
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle, SpaTypes};
use pw::stream::{StreamFlags, StreamState};

use super::screen::Output;
use crate::frame::xrgb_to_bgra;

/// How often a preview a still screen owes is looked for.
const PREVIEW_FLUSH: Duration = Duration::from_millis(100);

/// The largest side that is offered.
const MAX_SIDE: u32 = 8192;

/// Ends the loop.
pub(super) struct Quit;

/// The stream to read.
pub(super) struct Source {
    /// `None` connects to the daemon of the user's session.
    pub(super) remote: Option<OwnedFd>,
    pub(super) node: u32,
    /// The size to ask for first.
    pub(super) size: Option<(u32, u32)>,
}

/// The negotiated format.
#[derive(Clone, Copy)]
struct Format {
    width: u32,
    height: u32,
    /// `RGBx` or `RGBA`.
    swap_rb: bool,
}

/// Why the loop ended on its own.
#[derive(Clone)]
struct Failure {
    why: Rc<RefCell<Option<String>>>,
    main_loop: pw::main_loop::MainLoopRc,
}

impl Failure {
    fn set(&self, why: String) {
        self.why.borrow_mut().get_or_insert(why);
        self.main_loop.quit();
    }
}

/// Reads the stream into `output` until [`Quit`] (`Ok`) or until it fails (`Err`, the reason).
pub(super) fn run(source: Source, quit: pw::channel::Receiver<Quit>, output: &Arc<Output>) -> Result<(), String> {
    pw::init();
    let text = |error: pw::Error| error.to_string();
    let main_loop = pw::main_loop::MainLoopRc::new(None).map_err(text)?;
    let _quit = quit.attach(main_loop.loop_(), {
        let main_loop = main_loop.clone();
        move |Quit| main_loop.quit()
    });
    let context = pw::context::ContextRc::new(&main_loop, None).map_err(text)?;
    let core = match source.remote {
        Some(remote) => context.connect_fd_rc(remote, None),
        None => context.connect_rc(None),
    }
    .map_err(text)?;
    let failure = Failure {
        why: Rc::default(),
        main_loop: main_loop.clone(),
    };
    let _core_errors = core
        .add_listener_local()
        .error({
            let failure = failure.clone();
            move |id, _, _, message| {
                // Errors of other objects arrive as the state of the stream.
                if id == pw::core::PW_ID_CORE {
                    failure.set(format!("PipeWire: {message}"));
                }
            }
        })
        .register();
    let stream = pw::stream::StreamBox::new(
        &core,
        "moonbase-screen",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(text)?;
    let _listener = listen(&stream, &failure, output).map_err(text)?;
    let offer = serialize(&format_param(source.size));
    let mut offer = [Pod::from_bytes(&offer).ok_or("cannot describe the formats")?];
    // No `RT_PROCESS`: the copy does not run on the real time thread. `DONT_RECONNECT`: a source
    // that is gone must not be replaced by another one, such as a camera.
    stream
        .connect(
            Direction::Input,
            Some(source.node),
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT,
            &mut offer,
        )
        .map_err(text)?;
    let flush = main_loop.loop_().add_timer({
        let output = Arc::clone(output);
        move |_| output.flush_preview()
    });
    flush
        .update_timer(Some(PREVIEW_FLUSH), Some(PREVIEW_FLUSH))
        .into_result()
        .map_err(|error| error.to_string())?;
    main_loop.run();
    let why = failure.why.borrow_mut().take();
    why.map_or(Ok(()), Err)
}

/// Follows the state and the format of `stream`, and reads its frames.
fn listen(
    stream: &pw::stream::Stream,
    failure: &Failure,
    output: &Arc<Output>,
) -> Result<pw::stream::StreamListener<()>, pw::Error> {
    let format = Rc::new(Cell::new(None::<Format>));
    stream
        .add_local_listener::<()>()
        .state_changed({
            let failure = failure.clone();
            move |_, (), old, new| {
                tracing::debug!(?old, ?new, "screen stream");
                match new {
                    StreamState::Error(why) => failure.set(why),
                    StreamState::Unconnected if old != StreamState::Unconnected => {
                        failure.set("the stream was disconnected".to_owned());
                    }
                    _ => {}
                }
            }
        })
        .param_changed({
            let format = Rc::clone(&format);
            let failure = failure.clone();
            move |stream, (), id, param| {
                if id != ParamType::Format.as_raw() {
                    return;
                }
                format.set(param.and_then(parse_format));
                if format.get().is_none() {
                    return;
                }
                let buffers = serialize(&buffers_param());
                let Some(mut buffers) = Pod::from_bytes(&buffers).map(|pod| [pod]) else {
                    return;
                };
                if let Err(error) = stream.update_params(&mut buffers) {
                    failure.set(format!("cannot ask for buffers: {error}"));
                }
            }
        })
        .process({
            let format = Rc::clone(&format);
            let output = Arc::clone(output);
            move |stream, ()| {
                if let Some(format) = format.get() {
                    process(stream, format, &output);
                }
            }
        })
        .register()
}

/// Copies the newest buffer that holds a picture. Buffers go back to `PipeWire` when dropped.
fn process(stream: &pw::stream::Stream, format: Format, output: &Output) {
    let mut newest = None;
    while let Some(mut buffer) = stream.dequeue_buffer() {
        // A buffer without a picture (only metadata) must not replace one with a picture.
        let holds_a_picture = buffer.datas_mut().first().is_some_and(|data| {
            let chunk = data.chunk();
            chunk.size() > 0 && !chunk.flags().contains(ChunkFlags::CORRUPTED)
        });
        if holds_a_picture {
            newest = Some(buffer);
        }
    }
    let Some(mut buffer) = newest else {
        return;
    };
    let Some(data) = buffer.datas_mut().first_mut() else {
        return;
    };
    let offset = data.chunk().offset() as usize;
    let stride = usize::try_from(data.chunk().stride())
        .ok()
        .filter(|stride| *stride > 0)
        .unwrap_or(format.width as usize * 4);
    let Some(bytes) = data.data() else {
        return;
    };
    let Some(bytes) = bytes.get(offset % bytes.len().max(1)..) else {
        return;
    };
    // `None` for a buffer of the previous size, while the size changes.
    if let Some(bgra) = xrgb_to_bgra(format.width, format.height, stride, bytes, format.swap_rb) {
        output.frame(format.width, format.height, bgra);
    }
}

fn parse_format(param: &Pod) -> Option<Format> {
    let (media_type, media_subtype) = pw::spa::param::format_utils::parse_format(param).ok()?;
    if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
        return None;
    }
    let mut info = VideoInfoRaw::new();
    info.parse(param).ok()?;
    let swap_rb = match info.format() {
        VideoFormat::BGRx | VideoFormat::BGRA => false,
        VideoFormat::RGBx | VideoFormat::RGBA => true,
        _ => return None,
    };
    let Rectangle { width, height } = info.size();
    ((1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height)).then_some(Format { width, height, swap_rb })
}

fn choice<T: pw::spa::pod::CanonicalFixedSizedPod>(choice: ChoiceEnum<T>) -> Choice<T> {
    Choice(ChoiceFlags::empty(), choice)
}

fn format_param(size: Option<(u32, u32)>) -> Object {
    let (width, height) = size.unwrap_or((1920, 1080));
    let formats = [
        VideoFormat::BGRx,
        VideoFormat::BGRA,
        VideoFormat::RGBx,
        VideoFormat::RGBA,
    ];
    Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: vec![
            Property::new(
                FormatProperties::MediaType.as_raw(),
                Value::Id(Id(MediaType::Video.as_raw())),
            ),
            Property::new(
                FormatProperties::MediaSubtype.as_raw(),
                Value::Id(Id(MediaSubtype::Raw.as_raw())),
            ),
            Property::new(
                FormatProperties::VideoFormat.as_raw(),
                Value::Choice(ChoiceValue::Id(choice(ChoiceEnum::Enum {
                    default: Id(VideoFormat::BGRx.as_raw()),
                    alternatives: formats.iter().map(|format| Id(format.as_raw())).collect(),
                }))),
            ),
            Property::new(
                FormatProperties::VideoSize.as_raw(),
                Value::Choice(ChoiceValue::Rectangle(choice(ChoiceEnum::Range {
                    default: Rectangle { width, height },
                    min: Rectangle { width: 1, height: 1 },
                    max: Rectangle {
                        width: MAX_SIDE,
                        height: MAX_SIDE,
                    },
                }))),
            ),
            Property::new(
                FormatProperties::VideoFramerate.as_raw(),
                Value::Choice(ChoiceValue::Fraction(choice(ChoiceEnum::Range {
                    default: Fraction { num: 60, denom: 1 },
                    min: Fraction { num: 0, denom: 1 },
                    max: Fraction { num: 240, denom: 1 },
                }))),
            ),
        ],
    }
}

/// Buffers in shared memory, 2 to 16 of them.
fn buffers_param() -> Object {
    let memory = (1 << DataType::MemPtr.as_raw()) | (1 << DataType::MemFd.as_raw());
    Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                pw::spa::sys::SPA_PARAM_BUFFERS_buffers,
                Value::Choice(ChoiceValue::Int(choice(ChoiceEnum::Range {
                    default: 4,
                    min: 2,
                    max: 16,
                }))),
            ),
            Property::new(
                pw::spa::sys::SPA_PARAM_BUFFERS_dataType,
                Value::Choice(ChoiceValue::Int(choice(ChoiceEnum::Flags {
                    default: memory,
                    flags: Vec::new(),
                }))),
            ),
        ],
    }
}

/// The bytes of a parameter. Writing into memory does not fail.
fn serialize(object: &Object) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object.clone()))
        .map(|(cursor, _)| cursor.into_inner())
        .unwrap_or_default()
}
