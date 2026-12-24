//! Shared plumbing used by the various janitor services (archive, runner,
//! worker, publish, etc.).

pub mod content_negotiation;
pub mod loggerhead;
pub mod metrics;
#[cfg(feature = "testing")]
pub mod testing;

/// Require a leading `/` and drop any trailing `/`, so `/` means the root.
pub fn normalize_path_prefix(prefix: &str) -> Result<String, String> {
    if !prefix.starts_with('/') {
        return Err(format!("path prefix {:?} must start with /", prefix));
    }
    Ok(prefix.trim_end_matches('/').to_string())
}
