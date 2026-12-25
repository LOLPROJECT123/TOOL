//! The plain worktree routes while a repository is busy.

use super::*;

/// Two requests waiting for the repository must not hold up the runtime's two
/// workers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_requests_leave_the_workers_free() {
    let e = env();
    let lock = crate::worktrees::repo_lock(&e.ws);
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (held, taken) = std::sync::mpsc::channel::<()>();
    let holding = lock.clone();
    let holder = std::thread::spawn(move || {
        let _held = holding.lock().unwrap();
        held.send(()).unwrap();
        // Also ends when the test fails and the sender is dropped.
        let _ = released.recv();
    });
    taken.recv().unwrap();

    let requests = ["one", "two"].map(|task| {
        let app = e.app.clone();
        let body = json!({ "repo_path": e.ws.to_string_lossy(), "task_id": task });
        tokio::spawn(async move { call(&app, "POST", "/api/worktrees", Some(ROOT), Some(body)).await })
    });
    // The map, this test, the holder, and one for each request that waits.
    let started = std::time::Instant::now();
    while std::sync::Arc::strong_count(&lock) < 5 {
        // Failing drops `release`, which also ends the holder.
        assert!(started.elapsed() < std::time::Duration::from_secs(60), "the requests did not reach the repository lock");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let (ran, seen) = std::sync::mpsc::channel();
    tokio::spawn(async move { ran.send(()) });
    let free = seen.recv_timeout(std::time::Duration::from_secs(60)).is_ok();
    release.send(()).unwrap();
    for request in requests {
        let (status, body) = request.await.unwrap();
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    holder.join().unwrap();
    assert!(free, "a waiting request held a worker");
}
