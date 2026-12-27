//! Which card VA-API encodes on.
//!
//! A machine may have several render nodes, and the first is not always one that encodes (a
//! discrete card without VA-API, a virtual display). The probe tries each node and the first that
//! encodes is kept for the whole process: the stream, the recording and the benchmark all build
//! their arguments from it.

use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock};

/// Used until a probe says otherwise, and when no node can be listed.
const DEFAULT_NODE: &str = "/dev/dri/renderD128";
/// Where the render nodes are.
const DRI_DIR: &str = "/dev/dri";

/// The node the probe chose.
static CHOSEN: RwLock<Option<String>> = RwLock::new(None);
/// The node the user asked for.
static FORCED: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Probes and uses only `node` from now on. Call before the probe.
pub fn force_vaapi_device(node: PathBuf) {
    *FORCED.write().unwrap_or_else(PoisonError::into_inner) = Some(node);
}

/// The node the arguments name.
pub(crate) fn node() -> String {
    let chosen = CHOSEN.read().unwrap_or_else(PoisonError::into_inner);
    chosen.clone().unwrap_or_else(|| DEFAULT_NODE.to_owned())
}

/// Keeps the node that encoded.
pub(crate) fn keep(node: &Path) {
    *CHOSEN.write().unwrap_or_else(PoisonError::into_inner) = Some(node.to_string_lossy().into_owned());
}

/// The nodes to try: the forced one alone, else every render node, else the usual one.
pub(crate) fn to_probe() -> Vec<PathBuf> {
    let forced = FORCED.read().unwrap_or_else(PoisonError::into_inner).clone();
    nodes(forced, Path::new(DRI_DIR))
}

fn nodes(forced: Option<PathBuf>, dir: &Path) -> Vec<PathBuf> {
    if let Some(node) = forced {
        return vec![node];
    }
    let mut found: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let number = entry.file_name().to_str()?.strip_prefix("renderD")?.parse().ok()?;
            Some((number, entry.path()))
        })
        .collect();
    found.sort();
    if found.is_empty() {
        return vec![PathBuf::from(DEFAULT_NODE)];
    }
    found.into_iter().map(|(_, path)| path).collect()
}

/// The first node `encode` succeeds on, or why the last one did not.
pub(crate) async fn first_working<F>(nodes: Vec<PathBuf>, encode: impl Fn(PathBuf) -> F) -> Result<PathBuf, String>
where
    F: Future<Output = Result<(), String>>,
{
    let mut failure = "no render node".to_owned();
    for node in nodes {
        match encode(node.clone()).await {
            Ok(()) => return Ok(node),
            Err(reason) => {
                tracing::debug!(node = %node.display(), %reason, "VA-API does not encode on this card");
                failure = reason;
            }
        }
    }
    Err(failure)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn render_nodes_are_listed_by_number() {
        let dir = tempfile::tempdir().expect("temp dir");
        for name in [
            "card0",
            "renderD129",
            "renderD1000",
            "renderD128",
            "by-path",
            "renderDx",
        ] {
            std::fs::write(dir.path().join(name), b"").expect("file");
        }
        let expected: Vec<PathBuf> = ["renderD128", "renderD129", "renderD1000"]
            .iter()
            .map(|name| dir.path().join(name))
            .collect();
        assert_eq!(nodes(None, dir.path()), expected);
    }

    #[test]
    fn a_forced_node_is_the_only_one_and_no_node_leaves_the_usual_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let forced = PathBuf::from("/dev/dri/renderD130");
        assert_eq!(nodes(Some(forced.clone()), dir.path()), [forced]);
        assert_eq!(nodes(None, &dir.path().join("missing")), [PathBuf::from(DEFAULT_NODE)]);
    }

    #[tokio::test]
    async fn the_first_node_that_encodes_wins_and_later_ones_are_not_tried() {
        let tried = Mutex::new(Vec::new());
        let nodes: Vec<PathBuf> = ["a", "b", "c"].map(PathBuf::from).to_vec();
        let encode = |node: PathBuf| {
            tried.lock().expect("lock").push(node.clone());
            async move {
                if node == Path::new("a") {
                    Err("no encoder here".to_owned())
                } else {
                    Ok(())
                }
            }
        };
        assert_eq!(first_working(nodes, encode).await, Ok(PathBuf::from("b")));
        assert_eq!(*tried.lock().expect("lock"), ["a", "b"].map(PathBuf::from));
    }

    #[tokio::test]
    async fn with_no_working_node_the_last_reason_is_given() {
        let nodes = vec![PathBuf::from("a"), PathBuf::from("b")];
        let result = first_working(nodes, |node| async move { Err(node.display().to_string()) }).await;
        assert_eq!(result, Err("b".to_owned()));
    }
}
