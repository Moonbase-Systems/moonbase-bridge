//! `manifest.json` of a director plugin: reading and checking it (`docs/director-plugins.md`).
//!
//! The manifest is third-party input. It is checked key by key over raw JSON, not through serde,
//! so that an error names the path of the fault (`tools[0].fields[1].min: expected a number`).
//! Unknown keys are ignored: a later API may add some. Nothing here follows a link out of the
//! plugin folder.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use bridge_contract::{
    DIRECTOR_PLUGIN_API, PluginAudio, PluginField, PluginFrames, PluginInputs, PluginManifest, PluginRun,
    PluginSelectOption, PluginSignalText, PluginText, PluginTool, plugin_error,
};
use serde_json::{Map, Value};

/// Name of the manifest in a plugin folder.
pub const MANIFEST_FILE: &str = "manifest.json";
/// Largest manifest.
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

const MAX_ID: usize = 64;
const MAX_NAME: usize = 80;
const MAX_DESCRIPTION: usize = 400;
const MAX_VERSION: usize = 32;
const MAX_AUTHOR: usize = 120;
const MAX_HOMEPAGE: usize = 300;
const MAX_ARGS: usize = 32;
const MAX_FIELDS: usize = 32;
const MAX_TOOLS: usize = 32;
const MAX_FIELD_ID: usize = 40;
const MAX_UNIT: usize = 8;
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 32;
const FRAME_WIDTHS: std::ops::RangeInclusive<u64> = 64..=640;
const SAMPLE_RATES: [u32; 2] = [16_000, 48_000];

/// Why a plugin folder is `invalid`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ManifestError {
    /// A [`plugin_error`] code.
    pub code: &'static str,
    /// Names the path of the fault.
    pub message: String,
}

impl ManifestError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: plugin_error::MANIFEST_INVALID,
            message: message.into(),
        }
    }
}

type Checked<T> = Result<T, ManifestError>;

/// A plugin folder with a valid manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginFolder {
    /// The checked manifest.
    pub manifest: PluginManifest,
    /// The plugin folder.
    pub dir: PathBuf,
    /// The program of this machine, `None` when the manifest has none for it.
    pub program: Option<(PathBuf, Vec<String>)>,
}

/// `{os}-{arch}` of this machine, the key of `run`.
#[must_use]
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Read and check the manifest of the plugin folder `dir`, for the machine `platform`.
pub fn load_folder(dir: &Path, platform: &str) -> Checked<PluginFolder> {
    let root = dir
        .canonicalize()
        .map_err(|error| ManifestError::invalid(format!("cannot read the folder: {error}")))?;
    let manifest = parse_manifest(&read_manifest(dir, &root)?)?;
    let program = match manifest.run.get(platform) {
        None => None,
        Some(run) => {
            let path = format!("run.{platform}.program");
            let program = dir.join(&run.program);
            let real = program
                .canonicalize()
                .map_err(|error| ManifestError::invalid(format!("{path}: {}: {error}", run.program)))?;
            if !real.starts_with(&root) {
                return Err(ManifestError::invalid(format!(
                    "{path}: the file is a link out of the plugin folder"
                )));
            }
            if !real.is_file() {
                return Err(ManifestError::invalid(format!("{path}: not a file")));
            }
            Some((program, run.args.clone()))
        }
    };
    Ok(PluginFolder {
        manifest,
        dir: dir.to_path_buf(),
        program,
    })
}

fn read_manifest(dir: &Path, root: &Path) -> Checked<Vec<u8>> {
    let cannot = |error: std::io::Error| ManifestError::invalid(format!("{MANIFEST_FILE}: {error}"));
    let real = dir.join(MANIFEST_FILE).canonicalize().map_err(cannot)?;
    if !real.starts_with(root) {
        return Err(ManifestError::invalid(format!(
            "{MANIFEST_FILE}: a link out of the plugin folder"
        )));
    }
    // A pipe or a device would block the read.
    if !real.metadata().map_err(cannot)?.is_file() {
        return Err(ManifestError::invalid(format!("{MANIFEST_FILE}: not a file")));
    }
    let mut bytes = Vec::new();
    fs::File::open(&real)
        .map_err(cannot)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(cannot)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(ManifestError::invalid(format!(
            "{MANIFEST_FILE}: larger than {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    Ok(bytes)
}

/// Check the content of a manifest. The files it names are checked by [`load_folder`].
pub fn parse_manifest(bytes: &[u8]) -> Checked<PluginManifest> {
    // Editors on Windows like to add a byte order mark.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| ManifestError::invalid(format!("{MANIFEST_FILE}: not JSON: {error}")))?;
    let root = object(&value, MANIFEST_FILE)?;
    // First: a manifest of another API may break every other rule.
    let api = required(root, "api", "api")?;
    if api.as_u64() != Some(u64::from(DIRECTOR_PLUGIN_API)) {
        if api.is_number() {
            return Err(ManifestError {
                code: plugin_error::API_UNSUPPORTED,
                message: format!("api: {api} is not supported, this Bridge has {DIRECTOR_PLUGIN_API}"),
            });
        }
        return Err(ManifestError::invalid("api: expected the number 1"));
    }
    let id = string(required(root, "id", "id")?, "id")?;
    if !is_plugin_id(id) {
        return Err(ManifestError::invalid(format!(
            "id: must match ^[a-z0-9]+([._-][a-z0-9]+)*$ and be at most {MAX_ID} characters"
        )));
    }
    let homepage =
        optional_string(root, "homepage", "homepage", MAX_HOMEPAGE)?.filter(|address| address.starts_with("https://"));
    let mut reasons = BTreeMap::new();
    if let Some(value) = root.get("reasons") {
        for (code, entry) in object(value, "reasons")? {
            reasons.insert(code.clone(), text(entry, &format!("reasons.{code}"), None)?);
        }
    }
    let mut signals = BTreeMap::new();
    if let Some(value) = root.get("signals") {
        for (kind, entry) in object(value, "signals")? {
            let path = format!("signals.{kind}");
            let entry = object(entry, &path)?;
            let side = |key: &str| {
                entry
                    .get(key)
                    .map(|value| text(value, &format!("{path}.{key}"), None))
                    .transpose()
            };
            let name_path = format!("{path}.name");
            signals.insert(
                kind.clone(),
                PluginSignalText {
                    name: text(required(entry, "name", &name_path)?, &name_path, None)?,
                    on: side("on")?,
                    off: side("off")?,
                },
            );
        }
    }
    Ok(PluginManifest {
        api: DIRECTOR_PLUGIN_API,
        id: id.to_owned(),
        name: text(required(root, "name", "name")?, "name", Some((1, MAX_NAME)))?,
        description: root
            .get("description")
            .map(|value| text(value, "description", Some((0, MAX_DESCRIPTION))))
            .transpose()?,
        version: bounded(required(root, "version", "version")?, "version", MAX_VERSION)?,
        author: optional_string(root, "author", "author", MAX_AUTHOR)?,
        homepage,
        run: run_table(required(root, "run", "run")?)?,
        inputs: root.get("inputs").map(inputs).transpose()?.unwrap_or_default(),
        fields: root
            .get("fields")
            .map(|value| fields(value, "fields"))
            .transpose()?
            .unwrap_or_default(),
        tools: root.get("tools").map(tools).transpose()?.unwrap_or_default(),
        reasons,
        signals,
    })
}

/// `^[a-z0-9]+([._-][a-z0-9]+)*$`, at most 64 characters.
fn is_plugin_id(id: &str) -> bool {
    id.len() <= MAX_ID
        && id.split(['.', '_', '-']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// `^[a-zA-Z][a-zA-Z0-9_]*$`, at most 40 characters.
fn is_field_id(id: &str) -> bool {
    id.len() <= MAX_FIELD_ID
        && id.bytes().next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Why `program` is not a relative path inside the plugin folder, `None` when it is one.
fn path_fault(program: &str) -> Option<&'static str> {
    if program.is_empty() {
        Some("empty")
    } else if program.contains('\\') {
        Some("use `/`, not `\\`")
    } else if program.contains(':') {
        // A drive letter, or another stream of a file on NTFS.
        Some("must not contain `:`")
    } else if program.contains('\0') {
        Some("must not contain a zero byte")
    } else if program.starts_with('/') {
        Some("must be relative to the plugin folder")
    } else if program.split('/').any(|part| part == "..") {
        Some("must not contain `..`")
    } else if program.split('/').any(str::is_empty) {
        Some("has an empty part")
    } else {
        None
    }
}

fn run_table(value: &Value) -> Checked<BTreeMap<String, PluginRun>> {
    let mut table = BTreeMap::new();
    for (platform, entry) in object(value, "run")? {
        let path = format!("run.{platform}");
        let entry = object(entry, &path)?;
        let program_path = format!("{path}.program");
        let program = string(required(entry, "program", &program_path)?, &program_path)?;
        if let Some(fault) = path_fault(program) {
            return Err(ManifestError::invalid(format!("{program_path}: {fault}")));
        }
        let mut args = Vec::new();
        if let Some(value) = entry.get("args") {
            let list_path = format!("{path}.args");
            for (index, arg) in array(value, &list_path, Some(MAX_ARGS))?.iter().enumerate() {
                let arg_path = format!("{list_path}[{index}]");
                let arg = string(arg, &arg_path)?;
                if arg.contains('\0') {
                    return Err(ManifestError::invalid(format!(
                        "{arg_path}: must not contain a zero byte"
                    )));
                }
                args.push(arg.to_owned());
            }
        }
        table.insert(
            platform.clone(),
            PluginRun {
                program: program.to_owned(),
                args,
            },
        );
    }
    Ok(table)
}

fn inputs(value: &Value) -> Checked<PluginInputs> {
    let map = object(value, "inputs")?;
    let levels = map
        .get("levels")
        .map(|value| boolean(value, "inputs.levels"))
        .transpose()?
        .unwrap_or(false);
    let frames = match map.get("frames") {
        None | Some(Value::Bool(false)) => PluginFrames::Off(false),
        Some(Value::Object(frames)) => {
            let width = required(frames, "width", "inputs.frames.width")?
                .as_u64()
                .filter(|width| FRAME_WIDTHS.contains(width))
                .and_then(|width| u32::try_from(width).ok())
                .ok_or_else(|| ManifestError::invalid("inputs.frames.width: expected a whole number, 64 to 640"))?;
            PluginFrames::Width { width }
        }
        Some(_) => {
            return Err(ManifestError::invalid(
                "inputs.frames: expected false or { \"width\": n }",
            ));
        }
    };
    let audio = match map.get("audio") {
        None | Some(Value::Bool(false)) => PluginAudio::Off(false),
        Some(Value::Object(audio)) => {
            let sample_rate = required(audio, "sampleRate", "inputs.audio.sampleRate")?
                .as_u64()
                .and_then(|rate| u32::try_from(rate).ok())
                .filter(|rate| SAMPLE_RATES.contains(rate))
                .ok_or_else(|| ManifestError::invalid("inputs.audio.sampleRate: expected 16000 or 48000"))?;
            PluginAudio::Rate { sample_rate }
        }
        Some(_) => {
            return Err(ManifestError::invalid(
                "inputs.audio: expected false or { \"sampleRate\": n }",
            ));
        }
    };
    Ok(PluginInputs { levels, frames, audio })
}

fn tools(value: &Value) -> Checked<Vec<PluginTool>> {
    let mut seen = HashSet::new();
    let mut tools = Vec::new();
    for (index, entry) in array(value, "tools", Some(MAX_TOOLS))?.iter().enumerate() {
        let path = format!("tools[{index}]");
        let map = object(entry, &path)?;
        let id = unique_id(map, &path, &mut seen)?;
        let name_path = format!("{path}.name");
        let fields_path = format!("{path}.fields");
        tools.push(PluginTool {
            id,
            name: text(required(map, "name", &name_path)?, &name_path, Some((1, usize::MAX)))?,
            description: description(map, &path)?,
            fields: fields(required(map, "fields", &fields_path)?, &fields_path)?,
        });
    }
    Ok(tools)
}

fn unique_id(map: &Map<String, Value>, path: &str, seen: &mut HashSet<String>) -> Checked<String> {
    let path = format!("{path}.id");
    let id = string(required(map, "id", &path)?, &path)?;
    if !is_field_id(id) {
        return Err(ManifestError::invalid(format!(
            "{path}: must match ^[a-zA-Z][a-zA-Z0-9_]*$ and be at most {MAX_FIELD_ID} characters"
        )));
    }
    if !seen.insert(id.to_owned()) {
        return Err(ManifestError::invalid(format!("{path}: `{id}` is used twice")));
    }
    Ok(id.to_owned())
}

fn description(map: &Map<String, Value>, path: &str) -> Checked<Option<PluginText>> {
    map.get("description")
        .map(|value| text(value, &format!("{path}.description"), None))
        .transpose()
}

fn fields(value: &Value, path: &str) -> Checked<Vec<PluginField>> {
    let mut seen = HashSet::new();
    let mut fields = Vec::new();
    for (index, entry) in array(value, path, Some(MAX_FIELDS))?.iter().enumerate() {
        fields.push(field(entry, &format!("{path}[{index}]"), &mut seen)?);
    }
    Ok(fields)
}

fn field(value: &Value, path: &str, seen: &mut HashSet<String>) -> Checked<PluginField> {
    let map = object(value, path)?;
    let id = unique_id(map, path, seen)?;
    let type_path = format!("{path}.type");
    let kind = string(required(map, "type", &type_path)?, &type_path)?;
    let name_path = format!("{path}.name");
    let name = text(required(map, "name", &name_path)?, &name_path, Some((1, usize::MAX)))?;
    let description = description(map, path)?;
    let default_path = format!("{path}.default");
    let default = required(map, "default", &default_path)?;
    let at = |key: &str| format!("{path}.{key}");
    let bound = |key: &str| number(required(map, key, &at(key))?, &at(key));
    let unit = || optional_string(map, "unit", &at("unit"), MAX_UNIT);
    match kind {
        "toggle" => Ok(PluginField::Toggle {
            id,
            name,
            description,
            default: boolean(default, &default_path)?,
        }),
        "slider" | "number" => {
            let (min, max) = (bound("min")?, bound("max")?);
            if min > max {
                return Err(ManifestError::invalid(format!("{}: smaller than `min`", at("max"))));
            }
            let step = match map.get("step") {
                None => None,
                Some(value) => {
                    let step = number(value, &at("step"))?;
                    if step <= 0.0 {
                        return Err(ManifestError::invalid(format!("{}: must be above 0", at("step"))));
                    }
                    Some(step)
                }
            };
            let default = number(default, &default_path)?;
            if default < min || default > max {
                return Err(ManifestError::invalid(format!("{default_path}: outside min..max")));
            }
            let unit = unit()?;
            if kind == "number" {
                return Ok(PluginField::Number {
                    id,
                    name,
                    description,
                    min,
                    max,
                    step,
                    unit,
                    default,
                });
            }
            let step = step.ok_or_else(|| ManifestError::invalid(format!("{}: missing", at("step"))))?;
            let steps = (default - min) / step;
            if (steps - steps.round()).abs() > 1e-6 {
                return Err(ManifestError::invalid(format!(
                    "{default_path}: not on the grid min + k * step"
                )));
            }
            Ok(PluginField::Slider {
                id,
                name,
                description,
                min,
                max,
                step,
                unit,
                default,
            })
        }
        "select" => {
            let options = options(required(map, "options", &at("options"))?, &at("options"))?;
            let default = string(default, &default_path)?;
            if !options.iter().any(|option| option.value == default) {
                return Err(ManifestError::invalid(format!(
                    "{default_path}: not one of the options"
                )));
            }
            Ok(PluginField::Select {
                id,
                name,
                description,
                options,
                default: default.to_owned(),
            })
        }
        other => Err(ManifestError::invalid(format!("{type_path}: unknown type `{other}`"))),
    }
}

fn options(value: &Value, path: &str) -> Checked<Vec<PluginSelectOption>> {
    let list = array(value, path, Some(MAX_OPTIONS))?;
    if list.len() < MIN_OPTIONS {
        return Err(ManifestError::invalid(format!(
            "{path}: at least {MIN_OPTIONS} options"
        )));
    }
    let mut seen = HashSet::new();
    let mut options = Vec::new();
    for (index, entry) in list.iter().enumerate() {
        let path = format!("{path}[{index}]");
        let map = object(entry, &path)?;
        let value_path = format!("{path}.value");
        let value = string(required(map, "value", &value_path)?, &value_path)?;
        if !seen.insert(value) {
            return Err(ManifestError::invalid(format!("{value_path}: `{value}` is used twice")));
        }
        let name_path = format!("{path}.name");
        options.push(PluginSelectOption {
            value: value.to_owned(),
            name: text(required(map, "name", &name_path)?, &name_path, Some((1, usize::MAX)))?,
        });
    }
    Ok(options)
}

fn required<'a>(map: &'a Map<String, Value>, key: &str, path: &str) -> Checked<&'a Value> {
    map.get(key)
        .ok_or_else(|| ManifestError::invalid(format!("{path}: missing")))
}

fn object<'a>(value: &'a Value, path: &str) -> Checked<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| ManifestError::invalid(format!("{path}: expected an object")))
}

fn array<'a>(value: &'a Value, path: &str, most: Option<usize>) -> Checked<&'a [Value]> {
    let list = value
        .as_array()
        .ok_or_else(|| ManifestError::invalid(format!("{path}: expected an array")))?;
    match most {
        Some(most) if list.len() > most => Err(ManifestError::invalid(format!("{path}: at most {most} entries"))),
        _ => Ok(list),
    }
}

fn string<'a>(value: &'a Value, path: &str) -> Checked<&'a str> {
    value
        .as_str()
        .ok_or_else(|| ManifestError::invalid(format!("{path}: expected a string")))
}

fn boolean(value: &Value, path: &str) -> Checked<bool> {
    value
        .as_bool()
        .ok_or_else(|| ManifestError::invalid(format!("{path}: expected true or false")))
}

fn number(value: &Value, path: &str) -> Checked<f64> {
    value
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(|| ManifestError::invalid(format!("{path}: expected a number")))
}

fn bounded(value: &Value, path: &str, most: usize) -> Checked<String> {
    let text = string(value, path)?;
    if text.chars().count() > most {
        return Err(ManifestError::invalid(format!("{path}: at most {most} characters")));
    }
    Ok(text.to_owned())
}

fn optional_string(map: &Map<String, Value>, key: &str, path: &str, most: usize) -> Checked<Option<String>> {
    map.get(key).map(|value| bounded(value, path, most)).transpose()
}

/// A string or language code to string; `limits` are the fewest and most characters of each.
fn text(value: &Value, path: &str, limits: Option<(usize, usize)>) -> Checked<PluginText> {
    let one = |value: &str, path: &str| {
        let (least, most) = limits.unwrap_or((0, usize::MAX));
        let length = value.chars().count();
        if length < least {
            Err(ManifestError::invalid(format!("{path}: empty")))
        } else if length > most {
            Err(ManifestError::invalid(format!("{path}: at most {most} characters")))
        } else {
            Ok(value.to_owned())
        }
    };
    match value {
        Value::String(value) => Ok(PluginText::Plain(one(value, path)?)),
        Value::Object(map) if !map.is_empty() => {
            let mut languages = BTreeMap::new();
            for (language, value) in map {
                let path = format!("{path}.{language}");
                languages.insert(language.clone(), one(string(value, &path)?, &path)?);
            }
            Ok(PluginText::Localized(languages))
        }
        _ => Err(ManifestError::invalid(format!(
            "{path}: expected a string or {{ \"en\": string }}"
        ))),
    }
}

#[cfg(test)]
mod tests;
