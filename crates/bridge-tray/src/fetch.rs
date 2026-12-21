//! Redirects by hand, with the allow-list checked on every hop.

use std::io::Write;

use crate::api::{Fetch, Head};
use crate::release::AllowList;
use crate::update::UpdateError;

/// Most redirects followed.
pub const MAX_REDIRECTS: usize = 5;

/// GETs `url`, follows at most [`MAX_REDIRECTS`] allowed redirects, writes the final body to
/// `sink` and returns the last head.
pub fn get_following(
    fetch: &dyn Fetch,
    allow: &AllowList,
    url: &str,
    headers: &[(&str, String)],
    sink: &mut dyn Write,
    limit: u64,
    progress: &mut dyn FnMut(u64),
) -> Result<Head, UpdateError> {
    let _ = (fetch, allow, url, headers, sink, limit, progress);
    Err(UpdateError::Network("not implemented".to_owned()))
}
