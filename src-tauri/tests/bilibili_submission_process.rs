#[path = "../src/bilibili_guard.rs"]
mod bilibili_guard;

use bilibili_guard::{SubmissionGuard, CHECK_ORDER};
use std::{
    env, fs,
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

const TIME_LIMIT: Duration = Duration::from_secs(10);
const CREATED: &str =
    "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"code\":0,\"data\":{\"order_id\":42}}";
const CREATE_POST: &[u8] =
    b"POST /api/ticket/order/createV2 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n";

fn wait_for<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIME_LIMIT;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for worker or mock"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

struct Fixture {
    directory: PathBuf,
    server: TcpListener,
    requests: usize,
}

impl Fixture {
    fn new() -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let directory = env::temp_dir().join(format!(
            "tickets-submit-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        Self {
            directory,
            server,
            requests: 0,
        }
    }

    fn marker(&self) -> PathBuf {
        self.directory.join("bilibili-submission.pending")
    }

    fn spawn(&self, name: &str, gate: &str, timeout_ms: u64) -> Worker {
        Worker(
            Command::new(env::current_exe().unwrap())
                .args(["--ignored", "--exact", "submission_worker", "--nocapture"])
                .env("TICKETS_SUBMISSION_TEST_DIR", &self.directory)
                .env("TICKETS_SUBMISSION_TEST_WORKER", name)
                .env("TICKETS_SUBMISSION_TEST_GATE", gate)
                .env(
                    "TICKETS_SUBMISSION_TEST_ADDRESS",
                    self.server.local_addr().unwrap().to_string(),
                )
                .env("TICKETS_SUBMISSION_TEST_TIMEOUT", timeout_ms.to_string())
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn start(&self, gate: &str, workers: &[&str]) {
        for worker in workers {
            wait_for(|| {
                self.directory
                    .join(format!("ready-{worker}"))
                    .exists()
                    .then_some(())
            });
        }
        fs::write(self.directory.join(gate), []).unwrap();
    }

    fn result(&self, worker: &str) -> Option<String> {
        fs::read_to_string(self.directory.join(format!("result-{worker}"))).ok()
    }

    fn accept(&mut self) -> TcpStream {
        let mut socket = wait_for(|| match self.server.accept() {
            Ok((socket, _)) => Some(socket),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
            Err(error) => panic!("mock accept failed: {error}"),
        });
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(TIME_LIMIT)).unwrap();
        let mut request = vec![0; CREATE_POST.len()];
        socket.read_exact(&mut request).unwrap();
        assert_eq!(request, CREATE_POST);
        self.requests += 1;
        assert!(SubmissionGuard::pending(&self.marker()).unwrap());
        assert!(
            SubmissionGuard::acknowledge(&self.marker(), "stale").is_err(),
            "cannot acknowledge while POST is in flight"
        );
        socket
    }

    fn assert_requests(&self, expected: usize) {
        assert_eq!(self.requests, expected);
        assert!(
            matches!(self.server.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }

    fn assert_next_blocked(&self) {
        let mut restarted = self.spawn("next", "retry", 700);
        self.start("retry", &["next"]);
        assert!(restarted.wait().success());
        assert_eq!(self.result("next").as_deref(), Some(CHECK_ORDER));
        self.assert_requests(1);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

struct Worker(Child);

impl Worker {
    fn wait(&mut self) -> ExitStatus {
        wait_for(|| self.0.try_wait().unwrap())
    }

    fn kill(&mut self) {
        self.0.kill().unwrap();
        assert!(!self.wait().success());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn mock_post(address: SocketAddr, timeout: Duration) -> io::Result<String> {
    assert!(address.ip().is_loopback());
    let mut socket = TcpStream::connect_timeout(&address, TIME_LIMIT)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.write_all(CREATE_POST)?;
    let mut response = String::new();
    socket.read_to_string(&mut response)?;
    Ok(response)
}

#[test]
#[ignore = "child process entry point"]
fn submission_worker() {
    let directory = PathBuf::from(env::var_os("TICKETS_SUBMISSION_TEST_DIR").unwrap());
    let name = env::var("TICKETS_SUBMISSION_TEST_WORKER").unwrap();
    let gate = env::var("TICKETS_SUBMISSION_TEST_GATE").unwrap();
    let address = env::var("TICKETS_SUBMISSION_TEST_ADDRESS")
        .unwrap()
        .parse()
        .unwrap();
    let timeout = Duration::from_millis(
        env::var("TICKETS_SUBMISSION_TEST_TIMEOUT")
            .unwrap()
            .parse()
            .unwrap(),
    );
    let marker = directory.join("bilibili-submission.pending");
    fs::write(directory.join(format!("ready-{name}")), []).unwrap();
    wait_for(|| Path::new(&directory).join(&gate).exists().then_some(()));
    let result = SubmissionGuard::reserve(&marker)
        .and_then(|mut guard| {
            if directory.join(format!("pause-{name}")).exists() {
                fs::write(directory.join(format!("preparing-{name}")), []).unwrap();
                wait_for(|| {
                    directory
                        .join(format!("resume-{name}"))
                        .exists()
                        .then_some(())
                });
            }
            let response = guard.start(|| {
                assert!(SubmissionGuard::pending(&marker).unwrap());
                mock_post(address, timeout)
            })?;
            match response {
                Ok(response) if response == CREATED => {
                    guard.confirmed()?;
                    Ok("created".to_owned())
                }
                Ok(_) => Ok("unknown".into()),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    Ok("timeout".into())
                }
                Err(error) => panic!("unexpected worker I/O error: {error}"),
            }
        })
        .unwrap_or_else(|error| error);
    let result_path = directory.join(format!("result-{name}"));
    let temporary = directory.join(format!("writing-{name}"));
    fs::write(&temporary, result).unwrap();
    fs::rename(temporary, result_path).unwrap();
}

#[test]
fn filesystem_failure_sends_no_post() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.marker()).unwrap();
    assert!(SubmissionGuard::status(&fixture.marker()).is_err());
    let mut worker = fixture.spawn("failure", "start", 1000);
    fixture.start("start", &["failure"]);
    assert!(worker.wait().success());
    assert_eq!(
        fixture.result("failure").as_deref(),
        Some("无法打开会员购订单状态文件")
    );
    fixture.assert_requests(0);
}

#[test]
fn process_killed_after_mock_received_post_blocks_restart() {
    let mut fixture = Fixture::new();
    let mut first = fixture.spawn("first", "start", 9000);
    fixture.start("start", &["first"]);
    let socket = fixture.accept();
    first.kill();
    drop(socket);
    assert!(SubmissionGuard::pending(&fixture.marker()).unwrap());
    fixture.assert_next_blocked();
}

#[test]
fn two_simultaneous_processes_send_only_one_post() {
    let mut fixture = Fixture::new();
    let mut first = fixture.spawn("first", "start", 9000);
    let mut second = fixture.spawn("second", "start", 9000);
    fixture.start("start", &["first", "second"]);
    let mut socket = fixture.accept();
    let blocked = wait_for(|| fixture.result("first").or_else(|| fixture.result("second")));
    assert!(blocked.contains("已有一笔提交在途"));
    fixture.assert_requests(1);
    socket.write_all(CREATED.as_bytes()).unwrap();
    drop(socket);
    assert!(first.wait().success());
    assert!(second.wait().success());
    assert!([fixture.result("first"), fixture.result("second")].contains(&Some("created".into())));
    assert!(!SubmissionGuard::pending(&fixture.marker()).unwrap());
    fixture.assert_requests(1);
}

#[test]
fn timeout_blocks_the_other_process() {
    let mut fixture = Fixture::new();
    let mut first = fixture.spawn("first", "start", 1000);
    let mut second = fixture.spawn("next", "retry", 700);
    fixture.start("start", &["first"]);
    let socket = fixture.accept();
    assert!(first.wait().success());
    assert_eq!(fixture.result("first").as_deref(), Some("timeout"));
    fixture.start("retry", &["next"]);
    assert!(second.wait().success());
    assert_eq!(fixture.result("next").as_deref(), Some(CHECK_ORDER));
    fixture.assert_requests(1);
    drop(socket);
}

#[test]
fn unrecognized_response_blocks_the_other_process() {
    let mut fixture = Fixture::new();
    let mut first = fixture.spawn("first", "start", 9000);
    let mut second = fixture.spawn("next", "retry", 700);
    fixture.start("start", &["first"]);
    let mut socket = fixture.accept();
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"code\":0,\"data\":{}}")
        .unwrap();
    drop(socket);
    assert!(first.wait().success());
    assert_eq!(fixture.result("first").as_deref(), Some("unknown"));
    fixture.start("retry", &["next"]);
    assert!(second.wait().success());
    assert_eq!(fixture.result("next").as_deref(), Some(CHECK_ORDER));
    fixture.assert_requests(1);
}

#[test]
fn late_preparation_cannot_submit_after_the_first_order_succeeds() {
    let mut fixture = Fixture::new();
    for name in ["first", "late"] {
        fs::write(fixture.directory.join(format!("pause-{name}")), []).unwrap();
    }
    let mut first = fixture.spawn("first", "start-first", 9000);
    fixture.start("start-first", &["first"]);
    wait_for(|| {
        fixture
            .directory
            .join("preparing-first")
            .exists()
            .then_some(())
    });
    assert!(!SubmissionGuard::pending(&fixture.marker()).unwrap());

    let mut late = fixture.spawn("late", "start-late", 9000);
    fixture.start("start-late", &["late"]);
    wait_for(|| {
        (fixture.result("late").is_some() || fixture.directory.join("preparing-late").exists())
            .then_some(())
    });

    fs::write(fixture.directory.join("resume-first"), []).unwrap();
    let mut socket = fixture.accept();
    socket.write_all(CREATED.as_bytes()).unwrap();
    drop(socket);
    assert!(first.wait().success());
    assert_eq!(fixture.result("first").as_deref(), Some("created"));
    fs::write(fixture.directory.join("resume-late"), []).unwrap();
    assert!(late.wait().success());
    assert!(fixture.result("late").unwrap().contains("已有一笔提交在途"));
    fixture.assert_requests(1);
}

#[test]
fn old_dialog_cannot_acknowledge_the_next_timed_out_submission() {
    let mut fixture = Fixture::new();
    let path = fixture.marker();
    let mut first = fixture.spawn("first", "start-first", 9000);
    fixture.start("start-first", &["first"]);
    drop(fixture.accept()); // No success response: retain the first marker.
    assert!(first.wait().success());
    let old_dialog = SubmissionGuard::pending_id(&path).unwrap().unwrap();
    let other_dialog = SubmissionGuard::pending_id(&path).unwrap().unwrap();
    assert_eq!(old_dialog, other_dialog);
    SubmissionGuard::acknowledge(&path, &other_dialog).unwrap();

    let mut second = fixture.spawn("second", "start-second", 700);
    fixture.start("start-second", &["second"]);
    let _socket = fixture.accept();
    assert!(second.wait().success());
    assert_eq!(fixture.result("second").as_deref(), Some("timeout"));
    let current = SubmissionGuard::pending_id(&path).unwrap().unwrap();
    assert_ne!(old_dialog, current);
    assert!(SubmissionGuard::acknowledge(&path, &old_dialog).is_err());
    assert_eq!(
        SubmissionGuard::pending_id(&path).unwrap().as_ref(),
        Some(&current)
    );
    let mut next = fixture.spawn("next", "retry", 700);
    fixture.start("retry", &["next"]);
    assert!(next.wait().success());
    assert_eq!(fixture.result("next").as_deref(), Some(CHECK_ORDER));
    fixture.assert_requests(2);
    SubmissionGuard::acknowledge(&path, &current).unwrap();
    assert!(!SubmissionGuard::pending(&path).unwrap());
}

#[test]
fn shared_order_status_follows_another_process_without_clearing_protection() {
    let mut fixture = Fixture::new();
    let path = fixture.marker();
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "clear");
    assert!(!path.exists());

    fs::write(fixture.directory.join("pause-first"), []).unwrap();
    let mut first = fixture.spawn("first", "start-first", 9000);
    fixture.start("start-first", &["first"]);
    wait_for(|| {
        fixture
            .directory
            .join("preparing-first")
            .exists()
            .then_some(())
    });
    assert!(!SubmissionGuard::pending(&path).unwrap());
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "busy");
    assert!(SubmissionGuard::reserve(&path).is_err());

    fs::write(fixture.directory.join("resume-first"), []).unwrap();
    let mut socket = fixture.accept();
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "busy");
    socket.write_all(CREATED.as_bytes()).unwrap();
    drop(socket);
    assert!(first.wait().success());
    assert_eq!(fixture.result("first").as_deref(), Some("created"));
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "clear");

    let mut second = fixture.spawn("second", "start-second", 700);
    fixture.start("start-second", &["second"]);
    let _socket = fixture.accept();
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "busy");
    assert!(second.wait().success());
    assert_eq!(fixture.result("second").as_deref(), Some("timeout"));
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "review");
    assert_eq!(
        SubmissionGuard::reserve(&path).err().as_deref(),
        Some(CHECK_ORDER)
    );
    let id = SubmissionGuard::pending_id(&path).unwrap().unwrap();
    assert!(SubmissionGuard::acknowledge(&path, "stale").is_err());
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "review");
    fixture.assert_requests(2);
    SubmissionGuard::acknowledge(&path, &id).unwrap();
    assert_eq!(SubmissionGuard::status(&path).unwrap(), "clear");
}

#[test]
fn old_one_byte_marker_requires_matching_confirmation() {
    let fixture = Fixture::new();
    let path = fixture.marker();
    fs::write(&path, [0]).unwrap();
    assert_eq!(
        SubmissionGuard::reserve(&path).err().as_deref(),
        Some(CHECK_ORDER)
    );
    let current = SubmissionGuard::pending_id(&path).unwrap().unwrap();
    assert!(SubmissionGuard::acknowledge(&path, "stale").is_err());
    assert_eq!(
        SubmissionGuard::pending_id(&path).unwrap().as_ref(),
        Some(&current)
    );
    SubmissionGuard::acknowledge(&path, &current).unwrap();
    assert!(!SubmissionGuard::pending(&path).unwrap());
}
