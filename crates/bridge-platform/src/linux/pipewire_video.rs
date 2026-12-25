//! The `PipeWire` input stream of one screen or window. Shared memory only: no `DMA-BUF` and no
//! `VideoModifier`, so mutter, `KWin` and the wlroots portal send memory.
//!
//! A still screen sends no frames, which is not an error: there is no timeout.
//!
//! A source that goes away is seen in the registry. The session manager usually disconnects the
//! stream then, but it is not sure to: without that the last picture would stay for ever. The
//! state of the stream and its link say nothing here, as a still screen looks the same.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::spa::buffer::meta::MetaVideoCrop;
use pw::spa::buffer::{ChunkFlags, DataType};
use pw::spa::param::ParamType;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{ChoiceValue, Object, Pod, Property, Value};
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle, SpaTypes};
use pw::stream::{StreamFlags, StreamState};
use pw::types::ObjectType;

use super::screen::Output;
use crate::frame::xrgb_to_bgra;

/// How often a preview a still screen owes is looked for.
const PREVIEW_FLUSH: Duration = Duration::from_millis(100);

/// How long a picture may take after the source changed its size. Then the stream is woken.
const RESIZE_QUIET: Duration = Duration::from_secs(1);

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

/// Whether the source went quiet after it changed its size.
///
/// The portal of Hyprland (seen in 1.5.0) stops for good when a window changes its size while a
/// frame of it is copied. A stream that is paused and started again makes it go on. GNOME (seen in
/// 50.1) may leave a window as it was half way through the animation of its new size, until the
/// window draws again; the pause brings the finished picture. A still window sends nothing either,
/// so this is done once after a change of size and never without one.
#[derive(Debug, Default)]
struct ResizeWatch {
    size: Option<(u32, u32)>,
    /// The size of the newest picture. Mutter keeps the size of the format and changes only this.
    shown: Option<(u32, u32)>,
    /// The change or the newest picture after it.
    since: Option<Instant>,
}

impl ResizeWatch {
    fn format(&mut self, size: (u32, u32), now: Instant) {
        if self.size.replace(size).is_some_and(|old| old != size) {
            self.since = Some(now);
        }
    }

    fn picture(&mut self, size: (u32, u32), now: Instant) {
        let changed = self.shown.replace(size).is_some_and(|old| old != size);
        if changed || self.since.is_some() {
            self.since = Some(now);
        }
    }

    /// Whether to wake the stream now.
    fn quiet(&mut self, now: Instant) -> bool {
        let quiet = self
            .since
            .is_some_and(|since| now.duration_since(since) >= RESIZE_QUIET);
        if quiet {
            self.since = None;
        }
        quiet
    }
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

/// Whether the node of the source was there and is gone.
#[derive(Debug, Clone, Copy)]
struct SourceWatch {
    node: u32,
    seen: bool,
}

impl SourceWatch {
    const fn added(&mut self, id: u32, is_node: bool) {
        if id == self.node && is_node {
            self.seen = true;
        }
    }

    /// Whether this removal is the loss of the source. A node the registry never showed (a
    /// portal shows only what it allows) is not one, and a later object with the same id is not
    /// the source.
    const fn removed(&mut self, id: u32) -> bool {
        let lost = self.seen && id == self.node;
        if lost {
            self.seen = false;
        }
        lost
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
    let registry = core.get_registry_rc().map_err(text)?;
    let watch = Rc::new(Cell::new(SourceWatch {
        node: source.node,
        seen: false,
    }));
    let _globals = registry
        .add_listener_local()
        .global({
            let watch = Rc::clone(&watch);
            move |global| {
                let mut state = watch.get();
                state.added(global.id, global.type_ == ObjectType::Node);
                watch.set(state);
            }
        })
        .global_remove({
            let failure = failure.clone();
            move |id| {
                let mut state = watch.get();
                if state.removed(id) {
                    failure.set("its source is gone".to_owned());
                }
                watch.set(state);
            }
        })
        .register();
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "moonbase-screen",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(text)?;
    let resize = Rc::new(RefCell::new(ResizeWatch::default()));
    let _listener = listen(&stream, &failure, &resize, output).map_err(text)?;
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
        let stream = stream.clone();
        move |_| {
            output.flush_preview();
            if resize.borrow_mut().quiet(Instant::now()) {
                tracing::debug!("no picture after a change of size; the stream is woken");
                // An error arrives as the state of the stream as well.
                let _ = stream.set_active(false).and_then(|()| stream.set_active(true));
            }
        }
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
    resize: &Rc<RefCell<ResizeWatch>>,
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
            let resize = Rc::clone(resize);
            move |stream, (), id, param| {
                if id != ParamType::Format.as_raw() {
                    return;
                }
                format.set(param.and_then(parse_format));
                let Some(Format { width, height, .. }) = format.get() else {
                    return;
                };
                resize.borrow_mut().format((width, height), Instant::now());
                let (buffers, crop) = (serialize(&buffers_param()), serialize(&crop_param()));
                let (Some(buffers), Some(crop)) = (Pod::from_bytes(&buffers), Pod::from_bytes(&crop)) else {
                    return;
                };
                if let Err(error) = stream.update_params(&mut [buffers, crop]) {
                    failure.set(format!("cannot ask for buffers: {error}"));
                }
            }
        })
        .process({
            let format = Rc::clone(&format);
            let output = Arc::clone(output);
            let resize = Rc::clone(resize);
            move |stream, ()| {
                if let Some(size) = format.get().and_then(|format| process(stream, format, &output)) {
                    resize.borrow_mut().picture(size, Instant::now());
                }
            }
        })
        .register()
}

/// Copies the newest buffer that holds a picture, and says the size of that picture. Buffers go
/// back to `PipeWire` when dropped.
fn process(stream: &pw::stream::Stream, format: Format, output: &Output) -> Option<(u32, u32)> {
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
    let mut buffer = newest?;
    // Mutter sends a window in a buffer of the monitor's size and says here where the window is.
    let crop = buffer.find_meta::<MetaVideoCrop>().map(|crop| {
        let region = crop.meta_region();
        let (position, size) = (region.position(), region.size());
        Region {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        }
    });
    let data = buffer.datas_mut().first_mut()?;
    let offset = data.chunk().offset() as usize;
    let stride = usize::try_from(data.chunk().stride())
        .ok()
        .filter(|stride| *stride > 0)
        .unwrap_or(format.width as usize * 4);
    let bytes = data.data()?;
    let bytes = bytes.get(offset % bytes.len().max(1)..)?;
    // `None` for a buffer of the previous size, while the size changes.
    let (width, height, bgra) = picture(format, stride, bytes, crop)?;
    output.frame(width, height, bgra);
    Some((width, height))
}

/// The part of a buffer that holds the picture, as `SPA_META_VideoCrop` gives it.
#[derive(Debug, Clone, Copy)]
struct Region {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl Region {
    /// Its left and top edge, when it is not empty and lies inside a `width` by `height` frame.
    fn inside(self, width: u32, height: u32) -> Option<(u32, u32)> {
        let (x, y) = (u32::try_from(self.x).ok()?, u32::try_from(self.y).ok()?);
        let fits =
            |start: u32, length: u32, side: u32| length > 0 && start.checked_add(length).is_some_and(|end| end <= side);
        (fits(x, self.width, width) && fits(y, self.height, height)).then_some((x, y))
    }
}

/// The picture of one buffer as tight BGRA: the `crop` region when there is a usable one, else
/// the whole frame. One pass over the bytes. `None` when `bytes` are too short.
fn picture(format: Format, stride: usize, bytes: &[u8], crop: Option<Region>) -> Option<(u32, u32, Vec<u8>)> {
    // Before the crop: a buffer of another size than the format says is not read at all.
    let row = (format.width as usize).checked_mul(4)?;
    let whole = stride
        .checked_mul(format.height.checked_sub(1)? as usize)?
        .checked_add(row)?;
    if stride < row || bytes.len() < whole {
        return None;
    }
    let cropped = crop.and_then(|crop| {
        let (x, y) = crop.inside(format.width, format.height)?;
        let start = (y as usize)
            .checked_mul(stride)?
            .checked_add((x as usize).checked_mul(4)?)?;
        Some((start, crop.width, crop.height))
    });
    let (start, width, height) = cropped.unwrap_or((0, format.width, format.height));
    let bgra = xrgb_to_bgra(width, height, stride, bytes.get(start..)?, format.swap_rb)?;
    Some((width, height, bgra))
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

/// The metadata with the region of the picture. Without asking for it the buffers carry none.
fn crop_param() -> Object {
    let size = size_of::<pw::spa::sys::spa_meta_region>();
    Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                pw::spa::sys::SPA_PARAM_META_type,
                Value::Id(Id(pw::spa::sys::SPA_META_VideoCrop)),
            ),
            Property::new(
                pw::spa::sys::SPA_PARAM_META_size,
                Value::Int(i32::try_from(size).unwrap_or(i32::MAX)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_woken_once_when_no_picture_follows_a_new_size() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut watch = ResizeWatch::default();
        watch.format((800, 600), at(0));
        assert!(!watch.quiet(at(5000)), "the first size is no change");
        watch.format((800, 600), at(5000));
        assert!(!watch.quiet(at(9000)), "the same size is no change");
        watch.format((640, 480), at(9000));
        assert!(!watch.quiet(at(9900)));
        watch.picture((640, 480), at(9900));
        assert!(!watch.quiet(at(10_800)), "a picture starts the wait again");
        assert!(watch.quiet(at(10_900)));
        assert!(!watch.quiet(at(20_000)), "a still source is woken only once");
        // Mutter: the format stays, the part with the window grows.
        watch.picture((640, 480), at(20_000));
        assert!(!watch.quiet(at(29_000)), "a picture of the same size is no change");
        watch.picture((600, 400), at(29_000));
        assert!(!watch.quiet(at(29_900)));
        assert!(watch.quiet(at(30_000)));
    }

    /// 6 by 4 pixels with rows of 32 bytes; blue is the column, green the row.
    fn buffer() -> (Format, Vec<u8>) {
        let mut bytes = vec![0xee; 32 * 4];
        for (y, row) in (0_u8..).zip(bytes.chunks_mut(32)) {
            for (x, pixel) in (0_u8..6).zip(row.chunks_mut(4)) {
                pixel.copy_from_slice(&[x, y, 7, 0]);
            }
        }
        let format = Format {
            width: 6,
            height: 4,
            swap_rb: false,
        };
        (format, bytes)
    }

    fn expected(xs: std::ops::Range<u8>, ys: std::ops::Range<u8>) -> Vec<u8> {
        ys.flat_map(|y| xs.clone().flat_map(move |x| [x, y, 7, 255])).collect()
    }

    const fn region(x: i32, y: i32, width: u32, height: u32) -> Region {
        Region { x, y, width, height }
    }

    #[test]
    fn only_a_source_that_was_seen_can_be_lost() {
        let mut watch = SourceWatch { node: 7, seen: false };
        // Never shown: not lost.
        assert!(!watch.removed(7));
        // An object of another kind, or another node, is not the source.
        watch.added(7, false);
        watch.added(8, true);
        assert!(!watch.removed(7) && !watch.removed(8));
        watch.added(7, true);
        assert!(!watch.removed(8));
        assert!(watch.removed(7));
        // The id is used again.
        watch.added(7, false);
        assert!(!watch.removed(7));
    }

    #[test]
    fn a_region_is_cut_out_of_padded_rows() {
        let (format, bytes) = buffer();
        let got = picture(format, 32, &bytes, Some(region(2, 1, 3, 2))).unwrap();
        assert_eq!(got, (3, 2, expected(2..5, 1..3)));
    }

    #[test]
    fn a_region_may_reach_the_edges() {
        let (format, bytes) = buffer();
        let corner = picture(format, 32, &bytes, Some(region(4, 3, 2, 1))).unwrap();
        assert_eq!(corner, (2, 1, expected(4..6, 3..4)));
        // The last row of a buffer needs no padding.
        let tight = &bytes[..32 * 3 + 24];
        assert_eq!(picture(format, 32, tight, Some(region(4, 3, 2, 1))).unwrap(), corner);
    }

    #[test]
    fn without_a_usable_region_the_whole_frame_is_copied() {
        let (format, bytes) = buffer();
        let whole = (6, 4, expected(0..6, 0..4));
        for crop in [
            None,
            Some(region(0, 0, 0, 0)),
            Some(region(1, 1, 0, 2)),
            Some(region(1, 1, 2, 0)),
            Some(region(-1, 0, 3, 3)),
            Some(region(0, -1, 3, 3)),
            Some(region(4, 0, 3, 2)),
            Some(region(0, 3, 2, 2)),
            Some(region(6, 4, 1, 1)),
            Some(region(0, 0, 7, 4)),
            Some(region(1, 0, u32::MAX, 1)),
        ] {
            assert_eq!(picture(format, 32, &bytes, crop).unwrap(), whole, "{crop:?}");
        }
    }

    #[test]
    fn a_short_buffer_gives_nothing_even_when_the_region_would_fit() {
        let (format, bytes) = buffer();
        assert_eq!(picture(format, 32, &bytes[..100], Some(region(0, 0, 2, 2))), None);
        assert_eq!(picture(format, 20, &bytes, None), None);
    }
}
