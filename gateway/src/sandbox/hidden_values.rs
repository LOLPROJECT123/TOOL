//! A tool that shows a file to a model puts a `[REDACTED...` placeholder where
//! a secret was. Writing that text back would replace the real value, so a
//! file tool may not leave a file with more placeholders than it had. A file
//! that really contains one stays editable.
//!
//! An empty or new file has no value to lose.

use std::io::{self, Read, Seek, SeekFrom};

pub const REFUSAL: &str = "This would write a hidden value's placeholder into the file and lose the real value. Edit only the other lines.";

const MARKER: &[u8] = b"[REDACTED";

fn markers(bytes: &[u8]) -> usize {
    bytes.windows(MARKER.len()).filter(|w| *w == MARKER).count()
}

/// Whether the file has to be read before `new` may be written to it.
pub(super) fn must_read(new: &[u8]) -> bool {
    markers(new) > 0
}

/// Whether `new` may replace what `file` holds. `file` is the handle that is
/// then written, open at its start and readable when `must_read` says so; it
/// is left at its start.
pub(super) fn may_replace(file: &mut (impl Read + Seek), new: &[u8]) -> io::Result<bool> {
    if !must_read(new) {
        return Ok(true);
    }
    let mut now = Vec::new();
    file.read_to_end(&mut now)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(now.is_empty() || markers(new) <= markers(&now))
}

#[cfg(test)]
mod tests;
