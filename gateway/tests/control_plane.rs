use jcoding_gateway::config::GatewayConfig;
use jcoding_gateway::events::{EventOutput, EventSink};
use jcoding_gateway::grants::{
    Clock, GrantAuthority, MonotonicClock, OsRandom, ReserveError, Revocation,
};
use jcoding_gateway::json::{self, JsonValue};
use jcoding_gateway::server::{start_control_server, RunningControlServer};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("jcoding-gateway-it-{}-{id}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    _directory: TestDirectory,
    config_path: PathBuf,
    control_socket: PathBuf,
    data_socket: PathBuf,
    control_secret: String,
    provider_secret: String,
}

impl Fixture {
    fn new() -> Self {
        let directory = TestDirectory::new();
        let control_socket = directory.path().join("control.sock");
        let data_socket = directory.path().join("data.sock");
        let control_secret_file = directory.path().join("control-token");
        let provider_secret_file = directory.path().join("provider-key");
        let config_path = directory.path().join("config.json");
        let control_secret = "ab".repeat(32);
        let provider_secret = "provider-secret-SENTINEL".to_owned();

        fs::write(&control_secret_file, format!("{control_secret}\n")).unwrap();
        fs::write(&provider_secret_file, &provider_secret).unwrap();

        let mut config = String::from("{\"version\":1,\"control_socket\":");
        json::write_quoted(&mut config, control_socket.to_str().unwrap());
        config.push_str(",\"data_socket\":");
        json::write_quoted(&mut config, data_socket.to_str().unwrap());
        config.push_str(",\"control_secret_file\":");
        json::write_quoted(&mut config, control_secret_file.to_str().unwrap());
        config.push_str(",\"routes\":{\"primary\":{\"base_url\":\"https://api.example.invalid/v1\",\"allowed_hosts\":[\"api.example.invalid\"],\"provider_secret_file\":");
        json::write_quoted(&mut config, provider_secret_file.to_str().unwrap());
        config.push_str("}}}");
        fs::write(&config_path, config).unwrap();

        Self {
            _directory: directory,
            config_path,
            control_socket,
            data_socket,
            control_secret,
            provider_secret,
        }
    }

    fn load(&self) -> GatewayConfig {
        GatewayConfig::load(&self.config_path).unwrap()
    }
}

#[derive(Clone)]
struct SharedCapture(Arc<Mutex<Vec<String>>>);

impl SharedCapture {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    fn contents(&self) -> String {
        self.0.lock().unwrap().join("\n")
    }
}

impl EventOutput for SharedCapture {
    fn write_line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_owned());
    }
}

struct FixedClock(AtomicU64);

impl FixedClock {
    fn new(now: u64) -> Self {
        Self(AtomicU64::new(now))
    }

    fn set(&self, now: u64) {
        self.0.store(now, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

fn authority(config: &GatewayConfig, clock: Arc<dyn Clock>) -> Arc<Mutex<GrantAuthority>> {
    Arc::new(Mutex::new(GrantAuthority::new(
        config.route_ids(),
        clock,
        Box::new(OsRandom::open().unwrap()),
    )))
}

fn start_server(
    fixture: &Fixture,
    clock: Arc<dyn Clock>,
    capture: Option<SharedCapture>,
) -> (
    RunningControlServer,
    Arc<Mutex<GrantAuthority>>,
    SharedCapture,
) {
    let config = fixture.load();
    let authority = authority(&config, clock);
    let capture = capture.unwrap_or_else(SharedCapture::new);
    let events = Arc::new(EventSink::with_output(Box::new(capture.clone())));
    let running = start_control_server(
        config,
        Arc::clone(&authority),
        events,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    (running, authority, capture)
}

fn send_raw(socket: &Path, payload: &[u8]) -> String {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(payload).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.ends_with('\n'));
    response
}

fn send_request(socket: &Path, request: &str) -> String {
    let mut payload = request.as_bytes().to_vec();
    payload.push(b'\n');
    send_raw(socket, &payload)
}

fn parse_response(response: &str) -> JsonValue {
    json::parse(response).unwrap()
}

fn object_field<'a>(value: &'a JsonValue, name: &str) -> &'a JsonValue {
    value
        .as_object()
        .unwrap()
        .iter()
        .find_map(|(key, value)| (key == name).then_some(value))
        .unwrap_or_else(|| panic!("missing field {name}"))
}

fn string_field<'a>(value: &'a JsonValue, name: &str) -> &'a str {
    object_field(value, name).as_str().unwrap()
}

fn response_code(response: &str) -> String {
    string_field(&parse_response(response), "code").to_owned()
}

fn create_request(
    control_secret: &str,
    route: &str,
    model: &str,
    ttl_ms: u64,
    max_requests: u32,
    max_output_tokens: u32,
) -> String {
    format!(
        "{{\"version\":1,\"operation\":\"create\",\"control_token\":\"{control_secret}\",\"route\":\"{route}\",\"model\":\"{model}\",\"ttl_ms\":{ttl_ms},\"max_requests\":{max_requests},\"max_output_tokens\":{max_output_tokens}}}"
    )
}

fn revoke_request(control_secret: &str, grant_id: &str) -> String {
    format!(
        "{{\"version\":1,\"operation\":\"revoke\",\"control_token\":\"{control_secret}\",\"grant_id\":\"{grant_id}\"}}"
    )
}

#[test]
fn control_socket_contract_permissions_and_redacted_events() {
    let fixture = Fixture::new();
    let (running, authority, capture) =
        start_server(&fixture, Arc::new(MonotonicClock::new()), None);

    let socket_metadata = fs::symlink_metadata(&fixture.control_socket).unwrap();
    assert!(socket_metadata.file_type().is_socket());
    assert_eq!(socket_metadata.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        socket_metadata.uid(),
        fixture_parent_uid(&fixture.control_socket)
    );
    let parent_metadata = fs::symlink_metadata(fixture.control_socket.parent().unwrap()).unwrap();
    assert!(parent_metadata.file_type().is_dir());
    assert_eq!(parent_metadata.permissions().mode() & 0o777, 0o700);

    let health = send_request(
        &fixture.control_socket,
        r#"{"version":1,"operation":"health"}"#,
    );
    let health = parse_response(&health);
    assert_eq!(string_field(&health, "surface"), "control");
    assert_eq!(object_field(&health, "ready").to_json(), "true");

    let model = "model-SENTINEL";
    let created = send_request(
        &fixture.control_socket,
        &create_request(&fixture.control_secret, "primary", model, 5_000, 2, 1_024),
    );
    let created_value = parse_response(&created);
    let top_level: BTreeSet<_> = created_value
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(
        top_level,
        BTreeSet::from(["version", "ok", "grant_id", "run_token", "data_endpoint"])
    );
    let endpoint = object_field(&created_value, "data_endpoint");
    let endpoint_fields: BTreeSet<_> = endpoint
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(
        endpoint_fields,
        BTreeSet::from(["transport", "socket", "paths"])
    );
    assert_eq!(string_field(endpoint, "transport"), "unix_http");
    assert_eq!(
        string_field(endpoint, "socket"),
        fixture.data_socket.to_str().unwrap()
    );

    let grant_id = string_field(&created_value, "grant_id").to_owned();
    let run_token = string_field(&created_value, "run_token").to_owned();
    assert_eq!(grant_id.len(), 32);
    assert_eq!(run_token.len(), 64);
    for forbidden in [
        fixture.control_secret.trim_end(),
        fixture.provider_secret.as_str(),
        "primary",
        model,
    ] {
        assert!(!created.contains(forbidden), "response leaked {forbidden}");
    }

    let reserved = authority.lock().unwrap().reserve_token(&run_token).unwrap();
    assert_eq!(reserved.route(), "primary");
    assert_eq!(reserved.model(), model);

    let revoked = send_request(
        &fixture.control_socket,
        &revoke_request(&fixture.control_secret, &grant_id),
    );
    assert_eq!(string_field(&parse_response(&revoked), "result"), "revoked");
    let repeated = send_request(
        &fixture.control_socket,
        &revoke_request(&fixture.control_secret, &grant_id),
    );
    assert_eq!(
        string_field(&parse_response(&repeated), "result"),
        "not_found"
    );
    assert_eq!(
        authority.lock().unwrap().reserve_token(&run_token),
        Err(ReserveError::Unauthorized)
    );

    let unauthorized = send_request(
        &fixture.control_socket,
        &create_request(&"cd".repeat(32), "primary", model, 1, 1, 1),
    );
    assert_eq!(response_code(&unauthorized), "unauthorized");

    let malformed_sentinel = "MALFORMED_INPUT_SENTINEL";
    let malformed = send_request(
        &fixture.control_socket,
        &format!(r#"{{"version":1,"operation":"create","route":"{malformed_sentinel}""#),
    );
    assert_eq!(response_code(&malformed), "invalid_request");

    running.request_shutdown();
    let summary = running.wait().unwrap();
    assert_eq!(summary.remaining_connections(), 0);
    assert!(!fixture.control_socket.exists());

    let captured = capture.contents();
    for forbidden in [
        fixture.control_secret.trim_end(),
        fixture.provider_secret.as_str(),
        grant_id.as_str(),
        run_token.as_str(),
        "primary",
        model,
        malformed_sentinel,
    ] {
        assert!(
            !captured.contains(forbidden),
            "event output leaked {forbidden}"
        );
    }
    assert!(captured.contains("\"event\":\"gateway_ready\""));
    assert!(captured.contains("\"event\":\"control_shutdown\""));
}

#[test]
fn malformed_and_out_of_contract_requests_allocate_no_authority() {
    let fixture = Fixture::new();
    let (running, authority, _capture) =
        start_server(&fixture, Arc::new(MonotonicClock::new()), None);

    let valid_token = &fixture.control_secret;
    let cases = vec![
        (
            r#"{"version":2,"operation":"health"}"#.to_owned(),
            "unsupported_version",
        ),
        (
            r#"{"version":true,"operation":"health"}"#.to_owned(),
            "invalid_request",
        ),
        (
            r#"{"version":1,"operation":"health","extra":true}"#.to_owned(),
            "invalid_request",
        ),
        (
            r#"{"version":1,"version":1,"operation":"health"}"#.to_owned(),
            "invalid_request",
        ),
        (
            create_request(valid_token, "unknown", "model-a", 1, 1, 1),
            "invalid_route",
        ),
        (
            create_request(valid_token, "primary", "bad model", 1, 1, 1),
            "invalid_model",
        ),
        (
            create_request(valid_token, "primary", "model-a", 0, 1, 1),
            "invalid_limit",
        ),
        (
            create_request(valid_token, "primary", "model-a", 86_400_001, 1, 1),
            "invalid_limit",
        ),
        (
            create_request(valid_token, "primary", "model-a", 1, 0, 1),
            "invalid_limit",
        ),
        (
            create_request(valid_token, &"r".repeat(65), "model-a", 1, 1, 1),
            "invalid_route",
        ),
        (
            create_request(
                valid_token,
                "primary",
                &"m".repeat(jcoding_gateway::grants::MAX_MODEL_BYTES + 1),
                1,
                1,
                1,
            ),
            "invalid_model",
        ),
        (
            create_request(valid_token, "primary", "model-a", 1, 1, 131_073),
            "invalid_limit",
        ),
        (
            format!(
                "{{\"version\":1,\"operation\":\"create\",\"control_token\":\"{valid_token}\",\"route\":\"primary\",\"model\":\"model-a\",\"ttl_ms\":1,\"max_requests\":true,\"max_output_tokens\":1}}"
            ),
            "invalid_request",
        ),
        (
            revoke_request(valid_token, "not-a-grant-id"),
            "invalid_request",
        ),
        (r#"{"version":1,"operation":"health"}{}"#.to_owned(), "invalid_request"),
    ];
    for (request, expected) in cases {
        let response = send_request(&fixture.control_socket, &request);
        assert_eq!(response_code(&response), expected, "request: {request}");
        assert_eq!(authority.lock().unwrap().active_grant_count(), 0);
    }

    let health = r#"{"version":1,"operation":"health"}"#;
    let padded_health = format!(
        "{health}{}",
        " ".repeat(jcoding_gateway::protocol::MAX_CONTROL_REQUEST_BYTES - health.len())
    );
    let response = send_request(&fixture.control_socket, &padded_health);
    assert_eq!(
        object_field(&parse_response(&response), "ok").to_json(),
        "true"
    );

    let trailing = format!("{health}\n{{}}");
    let response = send_raw(&fixture.control_socket, trailing.as_bytes());
    assert_eq!(response_code(&response), "invalid_request");

    let response = send_raw(&fixture.control_socket, health.as_bytes());
    assert_eq!(response_code(&response), "invalid_request");

    let config = fixture.load();
    let shutdown_requested = AtomicBool::new(true);
    let result = jcoding_gateway::protocol::handle_frame(
        create_request(valid_token, "primary", "model-a", 1, 1, 1).as_bytes(),
        &config,
        &authority,
        &shutdown_requested,
    );
    let response = json::parse(std::str::from_utf8(result.body()).unwrap()).unwrap();
    assert_eq!(string_field(&response, "code"), "not_ready");
    assert_eq!(authority.lock().unwrap().active_grant_count(), 0);

    let oversized = "x".repeat(jcoding_gateway::protocol::MAX_CONTROL_REQUEST_BYTES + 1);
    let response = send_request(&fixture.control_socket, &oversized);
    assert_eq!(response_code(&response), "invalid_request");
    assert_eq!(authority.lock().unwrap().active_grant_count(), 0);

    running.request_shutdown();
    running.wait().unwrap();
}

#[test]
fn concurrent_socket_operations_preserve_identity_and_quota_authority() {
    let fixture = Fixture::new();
    let (running, authority, _capture) =
        start_server(&fixture, Arc::new(MonotonicClock::new()), None);

    let workers = 16;
    let barrier = Arc::new(Barrier::new(workers));
    let mut joins = Vec::new();
    for _ in 0..workers {
        let socket = fixture.control_socket.clone();
        let secret = fixture.control_secret.clone();
        let barrier = Arc::clone(&barrier);
        joins.push(thread::spawn(move || {
            barrier.wait();
            send_request(
                &socket,
                &create_request(&secret, "primary", "model-a", 10_000, 2, 1_024),
            )
        }));
    }
    let responses: Vec<_> = joins
        .into_iter()
        .map(|join| parse_response(&join.join().unwrap()))
        .collect();
    let ids: BTreeSet<_> = responses
        .iter()
        .map(|response| string_field(response, "grant_id").to_owned())
        .collect();
    let tokens: BTreeSet<_> = responses
        .iter()
        .map(|response| string_field(response, "run_token").to_owned())
        .collect();
    assert_eq!(ids.len(), workers);
    assert_eq!(tokens.len(), workers);

    let target = ids.iter().next().unwrap().clone();
    let revoke_barrier = Arc::new(Barrier::new(workers));
    let mut revocations = Vec::new();
    for _ in 0..workers {
        let socket = fixture.control_socket.clone();
        let secret = fixture.control_secret.clone();
        let target = target.clone();
        let revoke_barrier = Arc::clone(&revoke_barrier);
        revocations.push(thread::spawn(move || {
            revoke_barrier.wait();
            send_request(&socket, &revoke_request(&secret, &target))
        }));
    }
    let mut revoked = 0;
    let mut not_found = 0;
    for revocation in revocations {
        let response = parse_response(&revocation.join().unwrap());
        match string_field(&response, "result") {
            "revoked" => revoked += 1,
            "not_found" => not_found += 1,
            other => panic!("unexpected revoke result: {other}"),
        }
    }
    assert_eq!(revoked, 1);
    assert_eq!(not_found, workers - 1);

    let mut guarded = authority.lock().unwrap();
    assert_eq!(guarded.revoke(&target), Revocation::NotFound);
    assert_eq!(guarded.active_grant_count(), workers - 1);
    for response in responses {
        let token = string_field(&response, "run_token");
        if string_field(&response, "grant_id") == target {
            assert_eq!(
                guarded.reserve_token(token),
                Err(ReserveError::Unauthorized)
            );
        } else {
            guarded.reserve_token(token).unwrap();
        }
    }
    drop(guarded);

    running.request_shutdown();
    running.wait().unwrap();
}

#[test]
fn expiry_and_restart_fail_closed_and_reuse_only_the_clean_socket_path() {
    let fixture = Fixture::new();
    let clock = Arc::new(FixedClock::new(100));
    let (running, authority, _capture) = start_server(&fixture, clock.clone(), None);

    let created = send_request(
        &fixture.control_socket,
        &create_request(&fixture.control_secret, "primary", "model-a", 1_000, 2, 10),
    );
    let created = parse_response(&created);
    let expired_id = string_field(&created, "grant_id").to_owned();
    let expired_token = string_field(&created, "run_token").to_owned();
    clock.set(1_100);
    assert_eq!(
        authority.lock().unwrap().reserve_token(&expired_token),
        Err(ReserveError::Expired)
    );
    let expired_revoke = send_request(
        &fixture.control_socket,
        &revoke_request(&fixture.control_secret, &expired_id),
    );
    assert_eq!(
        string_field(&parse_response(&expired_revoke), "result"),
        "not_found"
    );

    let surviving = send_request(
        &fixture.control_socket,
        &create_request(&fixture.control_secret, "primary", "model-a", 5_000, 2, 10),
    );
    let surviving = parse_response(&surviving);
    let surviving_id = string_field(&surviving, "grant_id").to_owned();
    let surviving_token = string_field(&surviving, "run_token").to_owned();
    running.request_shutdown();
    running.wait().unwrap();
    assert!(!fixture.control_socket.exists());

    let (restarted, restarted_authority, _capture) = start_server(&fixture, clock, None);
    let revoked = send_request(
        &fixture.control_socket,
        &revoke_request(&fixture.control_secret, &surviving_id),
    );
    assert_eq!(
        string_field(&parse_response(&revoked), "result"),
        "not_found"
    );
    assert_eq!(
        restarted_authority
            .lock()
            .unwrap()
            .reserve_token(&surviving_token),
        Err(ReserveError::Unauthorized)
    );
    restarted.request_shutdown();
    restarted.wait().unwrap();
}

#[test]
fn stale_socket_is_preserved_and_connection_capacity_is_bounded() {
    let fixture = Fixture::new();
    let stale_listener = UnixListener::bind(&fixture.control_socket).unwrap();
    drop(stale_listener);
    assert!(fixture.control_socket.exists());

    let config = fixture.load();
    let error = start_control_server(
        config,
        authority(&fixture.load(), Arc::new(MonotonicClock::new())),
        Arc::new(EventSink::with_output(Box::new(SharedCapture::new()))),
        Arc::new(AtomicBool::new(false)),
    )
    .err()
    .unwrap();
    assert_eq!(error.reason_code(), "control_socket_exists");
    assert!(fs::symlink_metadata(&fixture.control_socket)
        .unwrap()
        .file_type()
        .is_socket());
    fs::remove_file(&fixture.control_socket).unwrap();

    let (running, _authority, capture) =
        start_server(&fixture, Arc::new(MonotonicClock::new()), None);
    let mut held = Vec::new();
    for _ in 0..jcoding_gateway::server::MAX_CONTROL_CONNECTIONS {
        held.push(UnixStream::connect(&fixture.control_socket).unwrap());
    }
    let mut rejected = UnixStream::connect(&fixture.control_socket).unwrap();
    rejected
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut byte = [0_u8; 1];
    assert_eq!(rejected.read(&mut byte).unwrap(), 0);
    drop(rejected);
    drop(held);

    running.request_shutdown();
    running.wait().unwrap();
    assert!(capture
        .contents()
        .contains("\"event\":\"control_saturation\""));
}

#[test]
fn incomplete_control_connection_is_bounded_and_reaped() {
    let fixture = Fixture::new();
    let (running, _authority, capture) =
        start_server(&fixture, Arc::new(MonotonicClock::new()), None);

    let mut stream = UnixStream::connect(&fixture.control_socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(b"{\"version\":1").unwrap();
    let started = Instant::now();
    let mut byte = [0_u8; 1];
    assert_eq!(stream.read(&mut byte).unwrap(), 0);
    assert!(started.elapsed() < Duration::from_secs(3));
    drop(stream);

    running.request_shutdown();
    let summary = running.wait().unwrap();
    assert_eq!(summary.remaining_connections(), 0);
    assert!(capture
        .contents()
        .contains("\"reason\":\"operation_timeout\""));
}

#[test]
fn invalid_configuration_reports_not_ready_without_creating_socket() {
    let fixture = Fixture::new();
    fs::write(
        fixture.config_path.parent().unwrap().join("control-token"),
        "invalid",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_jcoding-gateway"))
        .arg("--config")
        .arg(&fixture.config_path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!fixture.control_socket.exists());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("\"event\":\"gateway_not_ready\""));
    assert!(stderr.contains("\"reason\":\"control_secret_invalid\""));
    assert!(!stderr.contains(fixture.provider_secret.as_str()));
    assert!(!stderr.contains(&fixture.control_secret));
}

unsafe extern "C" {
    fn kill(process_id: i32, signal: i32) -> i32;
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn sigterm_stops_acceptance_within_the_grace_period_and_removes_the_socket() {
    let fixture = Fixture::new();
    let child = Command::new(env!("CARGO_BIN_EXE_jcoding-gateway"))
        .arg("--config")
        .arg(&fixture.config_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child = ChildGuard(Some(child));

    let readiness_deadline = Instant::now() + Duration::from_secs(3);
    while !fixture.control_socket.exists() && Instant::now() < readiness_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(fixture.control_socket.exists());

    let mut idle = UnixStream::connect(&fixture.control_socket).unwrap();
    idle.write_all(b"{\"version\":1").unwrap();
    thread::sleep(Duration::from_millis(50));

    let process_id = i32::try_from(child.0.as_ref().unwrap().id()).unwrap();
    // SAFETY: the process id belongs to the child created immediately above and
    // SIGTERM is the documented graceful shutdown trigger.
    assert_eq!(unsafe { kill(process_id, 15) }, 0);

    let shutdown_started = Instant::now();
    let status = loop {
        if let Some(status) = child.0.as_mut().unwrap().try_wait().unwrap() {
            break status;
        }
        if shutdown_started.elapsed() > Duration::from_millis(5_500) {
            panic!("gateway did not exit within the bounded shutdown window");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success());
    assert!(shutdown_started.elapsed() <= Duration::from_millis(5_500));
    assert!(!fixture.control_socket.exists());
    drop(idle);

    let mut stderr = String::new();
    child
        .0
        .as_mut()
        .unwrap()
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stderr.contains("\"event\":\"gateway_ready\""));
    assert!(stderr.contains("\"event\":\"control_shutdown\""));
    assert!(!stderr.contains(fixture.provider_secret.as_str()));
    assert!(!stderr.contains(&fixture.control_secret));
    child.0 = None;
}

fn fixture_parent_uid(socket: &Path) -> u32 {
    fs::symlink_metadata(socket.parent().unwrap())
        .unwrap()
        .uid()
}
