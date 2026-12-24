//! A tool that shows a file to a model puts a `[REDACTED...` placeholder where
//! a secret was. Writing that text back would replace the real value, so a
//! file tool may not leave a file with more placeholders than it had, and text
//! that holds one keeps every hidden value the file had. A file that really
//! contains one stays editable. Nor may an edit leave a value that was hidden
//! in the file where it is no longer hidden.
//!
//! An empty or new file has no value to lose.

use std::io::{self, Read, Seek, SeekFrom};

use super::git_guard::NotWritten;

pub const REFUSAL: &str = "This would write a hidden value's placeholder into the file and lose the real value. Edit only the other lines.";

pub const WOULD_SHOW: &str = "This edit would show a hidden value. Nothing was changed.";

const MARKER: &[u8] = b"[REDACTED";

fn markers(bytes: &[u8]) -> usize {
    bytes.windows(MARKER.len()).filter(|w| *w == MARKER).count()
}

/// Whether `new` holds a placeholder.
pub(super) fn must_read(new: &[u8]) -> bool {
    markers(new) > 0
}

/// Whether `new` may replace what `file` holds. `file` is the handle that is
/// then written, open at its start and readable when `typed_mark` is set; it
/// is left at its start. `typed_mark`: the text typed for this write holds a
/// placeholder. A file that already holds one is not otherwise restricted.
/// `carried` is the old file's hidden text that an edit copies into `new`.
/// `Some` says why it may not.
pub(super) fn may_replace(
    file: &mut (impl Read + Seek),
    new: &[u8],
    typed_mark: bool,
    carried: &[(usize, usize)],
) -> io::Result<Option<NotWritten>> {
    if !crate::egress::still_hidden(&String::from_utf8_lossy(new), carried) {
        return Ok(Some(NotWritten::WouldShow));
    }
    if !typed_mark {
        return Ok(None);
    }
    let mut now = Vec::new();
    file.read_to_end(&mut now)?;
    file.seek(SeekFrom::Start(0))?;
    let kept = now.is_empty()
        || (markers(new) <= markers(&now)
            && crate::egress::keeps_hidden(&String::from_utf8_lossy(&now), &String::from_utf8_lossy(new)));
    Ok((!kept).then_some(NotWritten::HiddenValue))
}

#[cfg(test)]
mod tests;
