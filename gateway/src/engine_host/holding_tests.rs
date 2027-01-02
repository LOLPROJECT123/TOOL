use super::*;

/// The state a stop leaves while the process is still being ended.
#[test]
fn a_stopped_server_holds_its_file_until_the_process_has_ended() {
    let host = Host::new(HostConfig {
        search_dirs: Some(Vec::new()),
        start_deadline: Duration::from_secs(1),
        probe_timeout: Duration::from_secs(1),
        end_limit: Duration::from_secs(1),
        system_config_dirs: Vec::new(),
    });
    let held = || holding(Some(&host));
    assert_eq!(held(), None);
    {
        let mut inner = host.shared.inner.lock().unwrap();
        inner.info = Some(RunInfo {
            program: "llama-server".into(),
            version: None,
            model_name: "tiny.gguf".into(),
            settings: StartRequest { model_id: "the-file".into(), ..Default::default() },
            cache_ram_mib: None,
            file_sha256: String::new(),
            vision: None,
        });
        inner.phase = Phase::Stopped;
        inner.busy = 1;
    }
    assert_eq!(held(), Some(Some("the-file".into())));
    host.shared.inner.lock().unwrap().info = None;
    assert_eq!(held(), Some(None));
    host.shared.inner.lock().unwrap().busy = 0;
    assert_eq!(held(), None);
    host.shared.inner.lock().unwrap().phase = Phase::Starting;
    assert_eq!(held(), Some(None));
}
