use super::DurableStore;

#[test]
fn no_agent_is_listed_until_one_reports() {
    let dir = tempfile::tempdir().unwrap();
    let store = DurableStore::open(&dir.path().join("agents.db")).unwrap();
    assert!(store.lifecycles.read().unwrap().is_empty());
}
