//! The camera list: V4L2 capture devices under `/dev`.
//!
//! The id is the `/dev/v4l/by-id/` link, which stays when the number of the node changes, or
//! `/dev/videoN` for a node without one (v4l2loopback, vivid). Reading the list asks each node
//! what it is and, once per camera, which modes it has. None of that starts a stream, so no LED
//! lights and a camera another program holds is listed too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bridge_contract::{Device, DeviceKind, VideoMode};
use v4l::format::FourCC;
use v4l::frameinterval::FrameIntervalEnum;
use v4l::framesize::FrameSizeEnum;
use v4l::video::Capture;

use crate::DeviceError;
use crate::camera::{CameraFormat, CameraMode, video_modes};

/// `V4L2_CAP_VIDEO_CAPTURE`: a node that delivers single-planar pictures.
pub(super) const VIDEO_CAPTURE: u32 = 0x0000_0001;

/// `V4L2_CAP_STREAMING`: the node takes buffers, as the session needs.
pub(super) const STREAMING: u32 = 0x0400_0000;

/// How long a camera that could not be read keeps its empty format list before the next try.
const FORMATS_RETRY: Duration = Duration::from_secs(30);

/// Sizes offered for a camera that takes any size on a grid.
const TYPICAL_SIZES: [(u32, u32); 11] = [
    (3840, 2160),
    (2560, 1440),
    (1920, 1080),
    (1600, 1200),
    (1280, 960),
    (1280, 720),
    (1024, 768),
    (800, 600),
    (640, 480),
    (640, 360),
    (320, 240),
];

/// Rates offered for a camera that takes any rate in a range.
const TYPICAL_RATES: [f64; 7] = [60.0, 50.0, 30.0, 25.0, 24.0, 15.0, 10.0];

/// What `VIDIOC_QUERYCAP` says about a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NodeInfo {
    /// The name of the camera.
    pub(super) card: String,
    /// What this node does, not the whole device (`device_caps`).
    pub(super) capabilities: u32,
}

/// The calls the list makes on a node, so tests can answer them.
pub(super) trait Probe {
    /// What the node is.
    fn info(&self, node: &Path) -> io::Result<NodeInfo>;
    /// The modes of the node in the formats Bridge reads.
    fn modes(&self, node: &Path) -> io::Result<Vec<CameraMode>>;
}

/// The nodes of this machine.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct V4l;

impl Probe for V4l {
    fn info(&self, node: &Path) -> io::Result<NodeInfo> {
        query_info(&v4l::Device::with_path(node)?)
    }

    fn modes(&self, node: &Path) -> io::Result<Vec<CameraMode>> {
        read_modes(&v4l::Device::with_path(node)?)
    }
}

/// `VIDIOC_QUERYCAP`. Not `Device::query_caps`, which panics on a name that is not UTF-8, as a
/// long name cut in the middle of a letter is.
#[allow(unsafe_code)]
pub(super) fn query_info(device: &v4l::Device) -> io::Result<NodeInfo> {
    let handle = device.handle();
    // SAFETY: a zeroed `v4l2_capability` is valid: it holds only integers and byte arrays.
    let mut capability: v4l::v4l_sys::v4l2_capability = unsafe { std::mem::zeroed() };
    // SAFETY: `VIDIOC_QUERYCAP` writes one `v4l2_capability`, which the pointer is valid for, and
    // `handle` keeps the descriptor open.
    unsafe {
        v4l::v4l2::ioctl(
            handle.fd(),
            v4l::v4l2::vidioc::VIDIOC_QUERYCAP,
            (&raw mut capability).cast(),
        )
    }?;
    Ok(NodeInfo {
        card: text(&capability.card),
        capabilities: capability.device_caps,
    })
}

/// A string of a driver: up to the first zero.
fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}

fn format_of(fourcc: FourCC) -> Option<CameraFormat> {
    match &fourcc.repr {
        b"NV12" => Some(CameraFormat::Nv12),
        b"YUYV" => Some(CameraFormat::Yuy2),
        b"MJPG" => Some(CameraFormat::Mjpeg),
        _ => None,
    }
}

/// Every mode of an open device in a format Bridge reads. None of these calls starts the stream.
pub(super) fn read_modes(device: &v4l::Device) -> io::Result<Vec<CameraMode>> {
    let mut modes = Vec::new();
    for description in Capture::enum_formats(device)? {
        let Some(format) = format_of(description.fourcc) else {
            continue;
        };
        let Ok(sizes) = Capture::enum_framesizes(device, description.fourcc) else {
            continue;
        };
        for size in sizes {
            let sizes = match size.size {
                FrameSizeEnum::Discrete(size) => vec![(size.width, size.height)],
                FrameSizeEnum::Stepwise(range) => stepwise_sizes(
                    (range.min_width, range.max_width, range.step_width),
                    (range.min_height, range.max_height, range.step_height),
                ),
            };
            for (width, height) in sizes {
                if width == 0 || height == 0 {
                    continue;
                }
                // A driver that does not list rates still captures; the rate is then unknown.
                let intervals =
                    Capture::enum_frameintervals(device, description.fourcc, width, height).unwrap_or_default();
                let mut rates: Vec<f64> = intervals
                    .into_iter()
                    .flat_map(|interval| match interval.interval {
                        FrameIntervalEnum::Discrete(time) => vec![rate_of(time.numerator, time.denominator)],
                        FrameIntervalEnum::Stepwise(range) => stepwise_rates(
                            rate_of(range.max.numerator, range.max.denominator),
                            rate_of(range.min.numerator, range.min.denominator),
                        ),
                    })
                    .collect();
                if rates.is_empty() {
                    rates.push(0.0);
                }
                modes.extend(rates.into_iter().map(|frame_rate| CameraMode {
                    width,
                    height,
                    frame_rate,
                    format,
                }));
            }
        }
    }
    Ok(modes)
}

/// Frames per second of a frame interval of `numerator / denominator` seconds, `0` when unknown.
fn rate_of(numerator: u32, denominator: u32) -> f64 {
    if numerator == 0 {
        0.0
    } else {
        f64::from(denominator) / f64::from(numerator)
    }
}

/// The typical rates between `slowest` and `fastest`, and `fastest` itself.
fn stepwise_rates(slowest: f64, fastest: f64) -> Vec<f64> {
    let mut rates = vec![fastest];
    rates.extend(
        TYPICAL_RATES
            .into_iter()
            .filter(|rate| *rate >= slowest && *rate < fastest),
    );
    rates
}

/// The largest size on the grid and the typical sizes that lie on it. Each side is
/// `(min, max, step)`.
fn stepwise_sizes(width: (u32, u32, u32), height: (u32, u32, u32)) -> Vec<(u32, u32)> {
    let on_grid = |value: u32, (min, max, step): (u32, u32, u32)| {
        value >= min && value <= max && (value - min).is_multiple_of(step.max(1))
    };
    let largest = |(min, max, step): (u32, u32, u32)| max.saturating_sub(max.saturating_sub(min) % step.max(1));
    let mut sizes = vec![(largest(width), largest(height))];
    for (x, y) in TYPICAL_SIZES {
        if on_grid(x, width) && on_grid(y, height) && !sizes.contains(&(x, y)) {
            sizes.push((x, y));
        }
    }
    sizes
}

/// The number of a `videoN` node.
fn node_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("video")?;
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| digits.parse().ok())?
}

/// Every video node under `dev` in the order of its number, with the id it is listed by. A node
/// several links or names lead to appears once. No video nodes, or no `dev` at all, is an empty
/// list.
fn nodes(dev: &Path) -> io::Result<Vec<(PathBuf, String)>> {
    let entries = match std::fs::read_dir(dev) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut numbered = BTreeMap::new();
    for entry in entries.flatten() {
        if let Some(number) = entry.file_name().to_str().and_then(node_number) {
            numbered.insert(number, entry.path());
        }
    }
    // Where each link leads. With two links to one node the first by name is taken.
    let mut links: Vec<PathBuf> = std::fs::read_dir(dev.join("v4l/by-id"))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    links.sort_unstable();
    let mut by_node: HashMap<PathBuf, &PathBuf> = HashMap::new();
    for link in &links {
        if let Ok(target) = std::fs::canonicalize(link) {
            by_node.entry(target).or_insert(link);
        }
    }
    let mut seen = Vec::new();
    let mut nodes = Vec::new();
    for path in numbered.into_values() {
        let Ok(target) = std::fs::canonicalize(&path) else {
            continue;
        };
        if seen.contains(&target) {
            continue;
        }
        let id = by_node
            .get(&target)
            .map_or(path.as_path(), |link| link.as_path())
            .to_str();
        if let Some(id) = id {
            nodes.push((path.clone(), id.to_owned()));
            seen.push(target);
        }
    }
    Ok(nodes)
}

/// What the last read of a camera's modes found, and when.
type Tried = (Vec<VideoMode>, Instant);

/// Reads the cameras. It lives as long as the device watcher, so it keeps the formats it read.
#[derive(Debug)]
pub(super) struct Cameras<P = V4l> {
    dev: PathBuf,
    probe: P,
    /// By id and node: the same camera on another node is read again.
    formats: HashMap<(String, PathBuf), Tried>,
    /// Nodes this user may not open, each warned about once.
    refused: HashSet<PathBuf>,
}

impl Default for Cameras {
    fn default() -> Self {
        Self::new(PathBuf::from("/dev"), V4l)
    }
}

impl<P: Probe> Cameras<P> {
    fn new(dev: PathBuf, probe: P) -> Self {
        Self {
            dev,
            probe,
            formats: HashMap::new(),
            refused: HashSet::new(),
        }
    }

    /// Every camera now.
    pub(super) fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        let nodes = nodes(&self.dev).map_err(|error| DeviceError(format!("/dev could not be read: {error}")))?;
        let mut devices = Vec::new();
        let mut present = Vec::new();
        self.refused
            .retain(|refused| nodes.iter().any(|(node, _)| node == refused));
        for (node, id) in nodes {
            let info = match self.probe.info(&node) {
                Ok(info) => info,
                // EACCES or EPERM: without a word the camera would just be missing.
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    if self.refused.insert(node.clone()) {
                        tracing::warn!(
                            %error,
                            node = %node.display(),
                            "this user may not open a camera: add the user to the video group and sign in again"
                        );
                    }
                    continue;
                }
                Err(error) => {
                    tracing::debug!(%error, node = %node.display(), "a video node could not be asked what it is");
                    continue;
                }
            };
            self.refused.remove(&node);
            // A camera has a second node for metadata, and there are output and codec nodes.
            if info.capabilities & VIDEO_CAPTURE == 0 {
                continue;
            }
            let key = (id.clone(), node);
            let formats = self.formats_of(&key);
            present.push(key);
            devices.push(Device {
                id: id.into(),
                kind: DeviceKind::Camera,
                name: if info.card.is_empty() {
                    "Camera".to_owned()
                } else {
                    info.card
                },
                // Linux has no default camera. The first node is the one programs open.
                is_default: devices.is_empty(),
                video: formats.first().copied(),
                formats: (!formats.is_empty()).then_some(formats),
            });
        }
        self.formats.retain(|key, _| present.contains(key));
        Ok(devices)
    }

    fn formats_of(&mut self, key: &(String, PathBuf)) -> Vec<VideoMode> {
        if let Some((formats, tried)) = self.formats.get(key)
            && (!formats.is_empty() || tried.elapsed() < FORMATS_RETRY)
        {
            return formats.clone();
        }
        let formats = match self.probe.modes(&key.1) {
            Ok(modes) => video_modes(&modes),
            Err(error) => {
                tracing::debug!(%error, node = %key.1.display(), "camera formats could not be read");
                Vec::new()
            }
        };
        self.formats.insert(key.clone(), (formats.clone(), Instant::now()));
        formats
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::os::unix::fs::symlink;
    use std::rc::Rc;

    use super::*;

    /// Answers for nodes by file name; an unknown one refuses like a node without permission.
    #[derive(Default)]
    struct Fake {
        nodes: RefCell<HashMap<String, (String, u32)>>,
        read: Rc<Cell<u32>>,
    }

    impl Fake {
        fn with(nodes: &[(&str, &str, u32)]) -> Self {
            Self {
                nodes: RefCell::new(
                    nodes
                        .iter()
                        .map(|(node, card, caps)| ((*node).to_owned(), ((*card).to_owned(), *caps)))
                        .collect(),
                ),
                read: Rc::default(),
            }
        }
    }

    impl Probe for Fake {
        fn info(&self, node: &Path) -> io::Result<NodeInfo> {
            let name = node.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            let (card, capabilities) = self
                .nodes
                .borrow()
                .get(name)
                .cloned()
                .ok_or_else(|| io::Error::from(io::ErrorKind::PermissionDenied))?;
            Ok(NodeInfo { card, capabilities })
        }

        fn modes(&self, _: &Path) -> io::Result<Vec<CameraMode>> {
            self.read.set(self.read.get() + 1);
            Ok([(640, 480, 30.0), (1280, 720, 30.0)]
                .map(|(width, height, frame_rate)| CameraMode {
                    width,
                    height,
                    frame_rate,
                    format: CameraFormat::Yuy2,
                })
                .to_vec())
        }
    }

    fn tree(nodes: &[&str], links: &[(&str, &str)]) -> tempfile::TempDir {
        let dev = tempfile::tempdir().unwrap();
        for node in nodes {
            std::fs::write(dev.path().join(node), "").unwrap();
        }
        if !links.is_empty() {
            let by_id = dev.path().join("v4l/by-id");
            std::fs::create_dir_all(&by_id).unwrap();
            for (link, node) in links {
                symlink(format!("../../{node}"), by_id.join(link)).unwrap();
            }
        }
        dev
    }

    fn ids(devices: &[Device], dev: &Path) -> Vec<String> {
        devices
            .iter()
            .map(|device| device.id.0.replace(dev.to_str().unwrap(), "/dev"))
            .collect()
    }

    #[test]
    fn a_camera_is_listed_by_its_link_without_the_metadata_node() {
        let dev = tree(
            &["video0", "video1", "video10", "video2", "videox", "media0"],
            &[
                ("usb-Cam-video-index0", "video0"),
                ("usb-Cam-video-index1", "video1"),
                ("z-second-link", "video0"),
                ("dangling", "video7"),
            ],
        );
        let probe = Fake::with(&[
            ("video0", "Cam", VIDEO_CAPTURE | STREAMING),
            // The metadata node of the same camera.
            ("video1", "Cam", 0x0080_0000 | STREAMING),
            ("video2", "", VIDEO_CAPTURE),
            ("video10", "Loopback", VIDEO_CAPTURE),
        ]);
        let mut cameras = Cameras::new(dev.path().to_owned(), probe);
        let list = cameras.list().unwrap();
        assert_eq!(
            ids(&list, dev.path()),
            ["/dev/v4l/by-id/usb-Cam-video-index0", "/dev/video2", "/dev/video10"]
        );
        let names: Vec<_> = list.iter().map(|device| device.name.as_str()).collect();
        assert_eq!(names, ["Cam", "Camera", "Loopback"]);
        assert_eq!(
            list.iter().map(|device| device.is_default).collect::<Vec<_>>(),
            [true, false, false]
        );
        assert_eq!(list[0].kind, DeviceKind::Camera);
        // Largest first, and `video` is the first of them.
        let formats = list[0].formats.as_ref().unwrap();
        assert_eq!((formats[0].width, formats[1].width), (1280, 640));
        assert_eq!(list[0].video, Some(formats[0]));
    }

    #[test]
    fn a_node_that_leads_to_a_listed_one_is_dropped() {
        let dev = tree(&["video0"], &[]);
        symlink("video0", dev.path().join("video3")).unwrap();
        let probe = Fake::with(&[("video0", "Cam", VIDEO_CAPTURE), ("video3", "Cam", VIDEO_CAPTURE)]);
        let list = Cameras::new(dev.path().to_owned(), probe).list().unwrap();
        assert_eq!(ids(&list, dev.path()), ["/dev/video0"]);
    }

    #[test]
    fn a_machine_without_video_nodes_has_an_empty_list() {
        let dev = tree(&[], &[]);
        let empty = Cameras::new(dev.path().to_owned(), Fake::default()).list();
        assert_eq!(empty.unwrap(), Vec::new());
        let missing = Cameras::new(dev.path().join("nowhere"), Fake::default()).list();
        assert_eq!(missing.unwrap(), Vec::new());
    }

    #[test]
    fn a_node_that_cannot_be_asked_is_left_out() {
        let dev = tree(&["video0", "video1"], &[]);
        let probe = Fake::with(&[("video1", "Cam", VIDEO_CAPTURE)]);
        let list = Cameras::new(dev.path().to_owned(), probe).list().unwrap();
        assert_eq!(ids(&list, dev.path()), ["/dev/video1"]);
    }

    #[test]
    fn a_refused_node_is_remembered_until_it_is_readable_or_gone() {
        let dev = tree(&["video0"], &[]);
        let node = dev.path().join("video0");
        let mut cameras = Cameras::new(dev.path().to_owned(), Fake::default());
        assert_eq!(cameras.list().unwrap(), Vec::new());
        assert_eq!(cameras.list().unwrap(), Vec::new());
        assert!(cameras.refused.contains(&node));
        // The user got access.
        cameras
            .probe
            .nodes
            .borrow_mut()
            .insert("video0".to_owned(), ("Cam".to_owned(), VIDEO_CAPTURE));
        assert_eq!(cameras.list().unwrap().len(), 1);
        assert!(cameras.refused.is_empty());
        // Refused again, then unplugged.
        cameras.probe.nodes.borrow_mut().clear();
        cameras.list().unwrap();
        assert!(cameras.refused.contains(&node));
        std::fs::remove_file(&node).unwrap();
        cameras.list().unwrap();
        assert!(cameras.refused.is_empty());
    }

    #[test]
    fn formats_are_read_once_for_a_camera_on_a_node() {
        let dev = tree(&["video0"], &[("cam", "video0")]);
        let probe = Fake::with(&[("video0", "Cam", VIDEO_CAPTURE), ("video4", "Cam", VIDEO_CAPTURE)]);
        let read = Rc::clone(&probe.read);
        let mut cameras = Cameras::new(dev.path().to_owned(), probe);
        cameras.list().unwrap();
        cameras.list().unwrap();
        assert_eq!(read.get(), 1);
        // Plugged in again as another node.
        std::fs::remove_file(dev.path().join("video0")).unwrap();
        assert_eq!(cameras.list().unwrap(), Vec::new());
        std::fs::write(dev.path().join("video4"), "").unwrap();
        std::fs::remove_file(dev.path().join("v4l/by-id/cam")).unwrap();
        symlink("../../video4", dev.path().join("v4l/by-id/cam")).unwrap();
        assert_eq!(cameras.list().unwrap().len(), 1);
        assert_eq!(read.get(), 2);
    }

    #[test]
    fn a_grid_of_sizes_gives_the_largest_and_the_typical_ones() {
        let sizes = stepwise_sizes((160, 1920, 16), (120, 1080, 8));
        assert_eq!(sizes[0], (1920, 1080));
        assert!(sizes.contains(&(1280, 720)) && sizes.contains(&(640, 480)));
        assert!(!sizes.contains(&(3840, 2160)));
        // 1080 is not on a grid of 16 rows from 16, and the largest size is rounded down to it.
        assert_eq!(stepwise_sizes((16, 1920, 16), (16, 1080, 16))[0], (1920, 1072));
        // A step of zero is one.
        assert_eq!(stepwise_sizes((640, 640, 0), (480, 480, 0)), [(640, 480)]);
    }

    #[test]
    fn a_range_of_rates_gives_the_fastest_and_the_typical_ones() {
        assert_eq!(stepwise_rates(15.0, 30.0), [30.0, 25.0, 24.0, 15.0]);
        assert!((rate_of(1001, 30_000) - 29.97).abs() < 0.001);
        assert!(rate_of(0, 30).abs() < f64::EPSILON);
    }

    #[test]
    fn a_driver_string_ends_at_the_zero_and_need_not_be_utf8() {
        assert_eq!(text(b"Cam\0junk"), "Cam");
        assert_eq!(text(b"Cam \xc5"), "Cam \u{fffd}");
    }

    #[test]
    fn only_the_three_formats_are_read() {
        assert_eq!(format_of(FourCC::new(b"NV12")), Some(CameraFormat::Nv12));
        assert_eq!(format_of(FourCC::new(b"YUYV")), Some(CameraFormat::Yuy2));
        assert_eq!(format_of(FourCC::new(b"MJPG")), Some(CameraFormat::Mjpeg));
        assert_eq!(format_of(FourCC::new(b"H264")), None);
    }
}
