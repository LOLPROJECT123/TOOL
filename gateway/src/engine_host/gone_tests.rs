use super::*;
use crate::model_integrity::{self, scanner::build_test_gguf};

#[test]
fn a_recorded_model_whose_file_is_not_there_is_not_offered() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let db = Database::open(&data.join("harness.db")).unwrap();
    let host = Host::new(HostConfig {
        search_dirs: Some(Vec::new()),
        start_deadline: Duration::from_secs(1),
        probe_timeout: Duration::from_secs(1),
        end_limit: Duration::from_secs(1),
        system_config_dirs: Vec::new(),
    });
    let stays = dir.path().join("stays.gguf");
    let goes = dir.path().join("goes.gguf");
    let part = dir.path().join("big-00001-of-00003.gguf");
    for path in [&stays, &goes, &part] {
        std::fs::write(path, build_test_gguf(Some("{{ messages }}"), &[])).unwrap();
        model_integrity::observe(&db, path).unwrap();
    }
    let offered = |name: &str| {
        let models = host.options(&db, &data).unwrap().models;
        let m = models.into_iter().find(|m| m.name == name).expect("still listed");
        (m.usable, m.note)
    };
    assert_eq!(offered("goes.gguf"), (true, None));
    std::fs::remove_file(&goes).unwrap();
    std::fs::remove_file(&part).unwrap();
    assert_eq!(offered("goes.gguf"), (false, Some(GONE)));
    assert_eq!(offered("stays.gguf"), (true, None));
    assert_eq!(offered("big-00001-of-00003.gguf"), (false, Some(SPLIT)));
}

/// Unix only: there a file in a folder's place gives an error of its own, and
/// Windows reports it as not found.
#[cfg(unix)]
#[test]
fn an_error_other_than_not_found_leaves_the_model_offered() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let db = Database::open(&data.join("harness.db")).unwrap();
    let host = Host::new(HostConfig {
        search_dirs: Some(Vec::new()),
        start_deadline: Duration::from_secs(1),
        probe_timeout: Duration::from_secs(1),
        end_limit: Duration::from_secs(1),
        system_config_dirs: Vec::new(),
    });
    let folder = dir.path().join("models");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("m.gguf");
    std::fs::write(&path, build_test_gguf(Some("{{ messages }}"), &[])).unwrap();
    model_integrity::observe(&db, &path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    std::fs::write(&folder, b"not a folder").unwrap();
    let models = host.options(&db, &data).unwrap().models;
    assert_eq!((models[0].usable, models[0].note), (true, None));
}
