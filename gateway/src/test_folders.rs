//! Temporary folders that stay until the test's runtime is gone.

use std::cell::RefCell;
use std::ops::Deref;
use tempfile::TempDir;

thread_local! {
    static HELD: RefCell<Vec<TempDir>> = const { RefCell::new(Vec::new()) };
}

/// A test's temporary folder. A task the test started, a server or a reply
/// still being finished, can have the database open until the test's runtime is
/// shut down, which is after the test's body, and Windows cannot delete a file
/// that is open. So a folder let go of inside a runtime is removed when the
/// test's thread ends.
pub(crate) struct Folder(Option<TempDir>);

impl From<TempDir> for Folder {
    fn from(dir: TempDir) -> Self {
        Folder(Some(dir))
    }
}

impl Deref for Folder {
    type Target = TempDir;

    fn deref(&self) -> &TempDir {
        self.0.as_ref().expect("taken only when dropped")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let Some(dir) = self.0.take() else { return };
        // Without a runtime there is no task to outlast.
        if tokio::runtime::Handle::try_current().is_ok() {
            // A thread that is already ending removes it here and now.
            let _ = HELD.try_with(|held| held.borrow_mut().push(dir));
        }
    }
}

/// Only Windows can turn this red: it cannot delete a database that is still
/// open.
#[test]
fn a_folder_stays_until_the_tasks_that_use_it_are_gone() {
    let path = std::thread::spawn(|| {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let dir = Folder::from(tempfile::tempdir().unwrap());
        let path = dir.path().to_path_buf();
        runtime.block_on(async move {
            let db = crate::db::Database::open(&dir.path().join("harness.db")).unwrap();
            tokio::spawn(async move {
                let _db = db;
                std::future::pending::<()>().await;
            });
        });
        path
    })
    .join()
    .unwrap();
    assert!(!path.exists(), "the test's folder was left behind");
}
