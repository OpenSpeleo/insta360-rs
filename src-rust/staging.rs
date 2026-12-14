//! Keep the original handle open so a replacement cannot reuse its file ID.
//! The check and subsequent filesystem operation cannot exclude a simultaneous
//! rename, but they must leave an already displaced staging path alone.
use std::path::Path;

use crate::{error::io_error, Error, Result};

pub(crate) fn verify(path: &Path, original: &same_file::Handle) -> Result<()> {
    // Handle::from_path follows links. A link back to the original would pass
    // the handle comparison but publishing the link would publish the wrong entry.
    let metadata = path
        .symlink_metadata()
        .map_err(|error| io_error(path, error))?;
    if (metadata.is_file() || metadata.is_dir())
        && same_file::Handle::from_path(path).map_err(|error| io_error(path, error))? == *original
    {
        return Ok(());
    }
    Err(Error::Media(format!(
        "staging path was replaced: {}",
        path.display()
    )))
}
