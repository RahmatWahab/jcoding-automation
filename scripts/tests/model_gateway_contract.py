#!/usr/bin/env python3
"""Offline executable contract oracle for the scoped model gateway.

The driver injects a fake upstream transport and monotonic clock into the
production gateway module. It uses only temporary Unix sockets: no DNS, TCP,
provider credential, Codex, GitHub, or database access occurs.
"""
import argparse
import contextlib
import importlib.util
import io
import json
import os
import socket
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path
from unittest import mock


class ContractFailure(AssertionError):
    pass


def require(condition, message):
    if not condition:
        raise ContractFailure(message)


class FakeClock:
    def __init__(self):
        self.value = 0.0
        self.pending_advance_ms = 0.0
        self.server_thread = None
        self.lock = threading.Lock()

    def __call__(self):
        with self.lock:
            if self.pending_advance_ms and threading.current_thread() is not self.server_thread:
                self.value += self.pending_advance_ms / 1000.0
                self.pending_advance_ms = 0.0
            return self.value

    def bind_server_thread(self):
        self.server_thread = threading.current_thread()

    def advance_after_accept_ms(self, milliseconds):
        with self.lock:
            self.pending_advance_ms += milliseconds

    def expire(self):
        with self.lock:
            self.value += 86_400.0
            self.pending_advance_ms = 0.0


class FakeResponse:
    def __init__(self, specification, release_event):
        self.status = int(specification["status"])
        self.headers = dict(specification.get("headers", {}))
        if "content_type" in specification:
            self.headers["Content-Type"] = specification["content_type"]
        self.chunks = [chunk.encode("utf-8") for chunk in specification.get("chunks", [])]
        self.index = 0
        self.hold_after_chunks = specification.get("hold_after_chunks")
        self.release_event = release_event

    def getheader(self, name, default=None):
        lowered = name.lower()
        for key, value in self.headers.items():
            if key.lower() == lowered:
                return value
        return default

    def read1(self, _size):
        if self.index == self.hold_after_chunks and not self.release_event.wait(3):
            raise OSError("streaming release timed out")
        if self.index >= len(self.chunks):
            return b""
        chunk = self.chunks[self.index]
        self.index += 1
        return chunk


class FakeTransportFactory:
    def __init__(self, specifications):
        self.specifications = list(specifications)
        self.requests = []
        self.release_event = threading.Event()
        self.lock = threading.Lock()

    def __call__(self, host, port, timeout):
        return FakeUpstream(self, host, port, timeout)

    def allocate_response(self):
        with self.lock:
            if not self.specifications:
                raise AssertionError("gateway made an unexpected provider call")
            return self.specifications.pop(0)


class FakeUpstream:
    def __init__(self, factory, host, port, timeout):
        self.factory = factory
        self.host = host
        self.port = port
        self.timeout = timeout
        self.response = None
        self.closed = False

    def request(self, method, path, body, headers):
        try:
            decoded_body = body.decode("utf-8")
            parsed_body = json.loads(decoded_body)
        except (UnicodeDecodeError, ValueError):
            decoded_body = body.decode("utf-8", errors="replace")
            parsed_body = None
        record = {
            "method": method,
            "path": path,
            "headers": {key.lower(): value for key, value in headers.items()},
            "body": decoded_body,
            "json": parsed_body,
        }
        with self.factory.lock:
            self.factory.requests.append(record)
        specification = self.factory.allocate_response()
        if specification.get("kind") == "disconnect":
            raise OSError("simulated upstream disconnect")
        self.response = FakeResponse(specification, self.factory.release_event)

    def getresponse(self):
        if self.response is None:
            raise OSError("upstream response unavailable")
        return self.response

    def close(self):
        self.closed = True


def load_gateway(path):
    sys.dont_write_bytecode = True
    specification = importlib.util.spec_from_file_location("contract_model_gateway", path)
    require(specification is not None and specification.loader is not None,
            "could not load gateway module")
    module = importlib.util.module_from_spec(specification)
    sys.modules[specification.name] = module
    specification.loader.exec_module(module)
    return module


def build_config(gateway, fixture, socket_path, grant=None, base_url=None, allowed_hosts=None):
    credentials = fixture["credentials"]
    route = fixture["provider_route"]
    policy = grant or {"ttl_ms": 10_000, "max_requests": 1, "max_output_tokens": 32}
    return gateway.GatewayConfig(
        run_token=credentials["run_token"],
        provider_secret=credentials["provider_secret"],
        model=credentials["model"],
        base_url=urllib.parse.urlsplit(base_url or route["base_url"]),
        allowed_hosts=tuple(allowed_hosts if allowed_hosts is not None else route["allowed_hosts"]),
        ttl_seconds=policy["ttl_ms"] / 1000.0,
        max_requests=policy["max_requests"],
        max_output_tokens=policy["max_output_tokens"],
        socket_path=str(socket_path),
    )


def request_wire_bytes(request):
    if "raw" in request:
        return request["raw"].encode("utf-8")

    headers = {key: str(value) for key, value in request.get("headers", {}).items()}
    if "json" in request:
        encoded = json.dumps(request["json"], ensure_ascii=False).encode("utf-8")
        if request.get("framing") == "chunked":
            boundaries = sorted(set(request.get("chunk_boundaries", [])))
            require(all(0 < boundary < len(encoded) for boundary in boundaries),
                    f"invalid chunk boundary in {request['id']}")
            parts = []
            previous = 0
            for boundary in boundaries + [len(encoded)]:
                parts.append(encoded[previous:boundary])
                previous = boundary
            body = b"".join(f"{len(part):x}\r\n".encode("ascii") + part + b"\r\n" for part in parts)
            body += b"0\r\n\r\n"
            headers["Transfer-Encoding"] = "chunked"
            headers.setdefault("Content-Type", "application/json")
        else:
            body = encoded
            headers.setdefault("Content-Type", "application/json")
            headers["Content-Length"] = str(len(body))
    elif "raw_body" in request:
        body = request["raw_body"].encode("utf-8")
        headers["Content-Length"] = str(len(body))
    else:
        body = b""
        headers["Content-Length"] = "0"

    lines = [f"POST {request['path']} HTTP/1.0", "Host: localhost"]
    lines.extend(f"{key}: {value}" for key, value in headers.items())
    return ("\r\n".join(lines) + "\r\n\r\n").encode("utf-8") + body


def parse_response_headers(lines):
    headers = {}
    for line in lines:
        name, separator, value = line.partition(":")
        if separator:
            headers.setdefault(name.strip().lower(), []).append(value.strip())
    return headers


def send_request(socket_path, wire, half_close=False, first_body_marker=None, on_first_body=None):
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    client.settimeout(5)
    try:
        client.connect(str(socket_path))
        client.sendall(wire)
        if half_close:
            client.shutdown(socket.SHUT_WR)

        header_bytes = bytearray()
        while b"\r\n\r\n" not in header_bytes:
            part = client.recv(4096)
            if not part:
                return {
                    "transport_closed": True,
                    "status": None,
                    "headers": {},
                    "body": b"",
                    "first_body": b"",
                }
            header_bytes.extend(part)
        raw_head, initial_body = bytes(header_bytes).split(b"\r\n\r\n", 1)
        lines = raw_head.decode("iso-8859-1").split("\r\n")
        status = int(lines[0].split(" ", 2)[1])
        headers = parse_response_headers(lines[1:])
        body = bytearray(initial_body)
        first_body = b""
        if first_body_marker is not None:
            marker = first_body_marker.encode("utf-8")
            while marker not in body:
                part = client.recv(4096)
                if not part:
                    break
                body.extend(part)
            first_body = bytes(body)
            if on_first_body is not None:
                on_first_body()
        while True:
            part = client.recv(4096)
            if not part:
                break
            body.extend(part)
        return {
            "transport_closed": False,
            "status": status,
            "headers": headers,
            "body": bytes(body),
            "first_body": first_body,
        }
    finally:
        client.close()


def assert_redacted(result, fixture, request_id):
    markers = fixture["redaction"]["must_not_appear_in_responses_or_logs"]
    header_values = " ".join(
        value for values in result["headers"].values() for value in values
    )
    representation = result["body"].decode("utf-8", errors="replace") + "\n" + header_values
    for marker in markers:
        require(marker not in representation,
                f"forbidden credential marker leaked in response for {request_id}")


def assert_upstream_request(actual, expected, request_id):
    require(actual["method"] == "POST", f"upstream method mismatch for {request_id}")
    require(actual["path"] == expected["path"],
            f"upstream path mismatch for {request_id}")
    if "json" in expected:
        require(actual["json"] == expected["json"],
                f"upstream JSON mismatch for {request_id}")
    actual_headers = actual["headers"]
    for name, value in expected.get("headers", {}).items():
        require(actual_headers.get(name.lower()) == value,
                f"upstream header mismatch for {request_id}: {name}")
    for name in expected.get("headers_absent", []):
        require(name.lower() not in actual_headers,
                f"forbidden upstream header forwarded for {request_id}: {name}")


def assert_request_expectation(result, expectation, factory, request_id):
    if expectation.get("transport_closed"):
        require(result["transport_closed"],
                f"expected closed transport for {request_id}")
    else:
        require(not result["transport_closed"],
                f"gateway closed transport before response for {request_id}")
        require(result["status"] == expectation["status"],
                f"status mismatch for {request_id}: observed {result['status']}")

    if "content_type" in expectation:
        observed_types = result["headers"].get("content-type", [])
        observed = observed_types[0].split(";", 1)[0] if observed_types else ""
        require(observed == expectation["content_type"],
                f"content type mismatch for {request_id}: observed {observed}")
    if "connection" in expectation:
        require(result["headers"].get("connection") == [expectation["connection"]],
                f"connection header mismatch for {request_id}")

    decoded_body = result["body"].decode("utf-8", errors="replace")
    if "body_equals" in expectation:
        require(decoded_body == expectation["body_equals"],
                f"response body mismatch for {request_id}")
    if "body_contains" in expectation:
        require(expectation["body_contains"] in decoded_body,
                f"response body missing expected result for {request_id}")
    if "first_body_contains" in expectation:
        first_body = result["first_body"].decode("utf-8", errors="replace")
        require(expectation["first_body_contains"] in first_body,
                f"stream was buffered instead of flushed for {request_id}")
    for header in expectation.get("response_headers_absent", []):
        require(header.lower() not in result["headers"],
                f"forbidden response header present for {request_id}: {header}")

    require(len(factory.requests) == expectation["upstream_attempts"],
            f"provider call count mismatch for {request_id}")
    if "upstream_request" in expectation:
        assert_upstream_request(factory.requests[-1], expectation["upstream_request"], request_id)


def start_scenario_server(gateway, config, factory, clock):
    server_errors = []

    def serve():
        try:
            clock.bind_server_thread()
            gateway.serve(config, upstream_factory=factory, clock=clock)
        except BaseException as exc:  # Preserve the exact thread failure for the driver.
            server_errors.append(exc)

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    deadline = time.monotonic() + 3
    socket_path = Path(config.socket_path)
    while time.monotonic() < deadline:
        if socket_path.exists():
            if stat.S_IMODE(socket_path.stat().st_mode) == 0o600:
                return thread, server_errors, socket_path
        if server_errors:
            raise ContractFailure(f"gateway server failed before readiness: {type(server_errors[0]).__name__}")
        require(thread.is_alive(), "gateway server exited before socket readiness")
        time.sleep(0.01)
    raise ContractFailure("timed out waiting for gateway socket")


def stop_scenario_server(thread, clock):
    clock.expire()
    thread.join(2.5)
    require(not thread.is_alive(), "gateway server did not stop after grant expiry")


def run_scenario(gateway, fixture, scenario, temporary_root, index):
    socket_path = temporary_root / f"scenario-{index}.sock"
    clock = FakeClock()
    factory = FakeTransportFactory(scenario["upstream_responses"])
    config = build_config(gateway, fixture, socket_path, grant=scenario["grant"])
    output = io.StringIO()
    errors = io.StringIO()

    thread = None
    server_errors = []
    try:
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(errors):
            thread, server_errors, socket_path = start_scenario_server(
                gateway, config, factory, clock)
            require(stat.S_IMODE(socket_path.stat().st_mode) == 0o600,
                    f"socket mode is not 0600 for {scenario['id']}")

            for request in scenario["requests"]:
                if "advance_clock_ms" in request:
                    # Expire from the accepted handler thread, not before the client
                    # connects. This keeps the accept loop alive under any scheduling
                    # delay between connection and grant-authority enforcement.
                    clock.advance_after_accept_ms(request["advance_clock_ms"])
                expectation = request["expect"]
                first_marker = expectation.get("first_body_contains")
                result = send_request(
                    socket_path,
                    request_wire_bytes(request),
                    half_close=request.get("half_close", False),
                    first_body_marker=first_marker,
                    on_first_body=factory.release_event.set if first_marker else None,
                )
                assert_redacted(result, fixture, f"{scenario['id']}/{request['id']}")
                assert_request_expectation(
                    result, expectation, factory, f"{scenario['id']}/{request['id']}")
    finally:
        if thread is not None:
            stop_scenario_server(thread, clock)
    require(not server_errors,
            f"gateway server thread failed for {scenario['id']}: "
            f"{type(server_errors[0]).__name__ if server_errors else 'none'}")

    captured = output.getvalue() + "\n" + errors.getvalue()
    for marker in fixture["redaction"]["must_not_appear_in_responses_or_logs"]:
        require(marker not in captured,
                f"forbidden credential marker emitted in gateway logs for {scenario['id']}")


def check_origin_cases(gateway, fixture, temporary_root):
    for case in fixture["origin_cases"]:
        try:
            build_config(
                gateway,
                fixture,
                temporary_root / f"origin-{case['id']}.sock",
                base_url=case["base_url"],
                allowed_hosts=case["allowed_hosts"],
            )
            accepted = True
        except ValueError:
            accepted = False
        require(accepted == case["accepted"],
                f"origin acceptance mismatch for {case['id']}")


def check_resolver_cases(gateway, fixture):
    for case in fixture["resolver_cases"]:
        addresses = [
            (
                socket.AF_INET6 if ":" in address else socket.AF_INET,
                socket.SOCK_STREAM,
                socket.IPPROTO_TCP,
                "",
                (address, 443),
            )
            for address in case["addresses"]
        ]
        with mock.patch.object(gateway.socket, "getaddrinfo", return_value=addresses), \
                mock.patch.object(gateway.socket, "socket") as socket_factory, \
                mock.patch.object(gateway.ssl, "create_default_context") as tls_context:
            raw_socket = socket_factory.return_value
            tls_context.return_value.wrap_socket.return_value = mock.sentinel.wrapped_socket
            connection = gateway.PinnedHTTPS("api.openai.com", 443, timeout=1)
            try:
                connection.connect()
                accepted = True
            except ValueError:
                accepted = False
            require(accepted == case["accepted"],
                    f"resolver acceptance mismatch for {case['id']}")
            if case["accepted"]:
                raw_socket.settimeout.assert_called_once_with(1)
                raw_socket.connect.assert_called_once_with(addresses[0][4])
                tls_context.return_value.wrap_socket.assert_called_once_with(
                    raw_socket, server_hostname="api.openai.com")
            else:
                socket_factory.assert_not_called()


def production_environment(fixture, case):
    environment = {
        "PATH": os.defpath,
        "JCODING_GATEWAY_TOKEN": fixture["credentials"]["run_token"],
        "JCODING_PROVIDER_SECRET": fixture["credentials"]["provider_secret"],
        "JCODING_GATEWAY_MODEL": fixture["credentials"]["model"],
        "JCODING_GATEWAY_UPSTREAM": case["base_url"],
        "JCODING_GATEWAY_HOSTS": json.dumps(case["allowed_hosts"]),
        "JCODING_GATEWAY_OUTPUT": "32",
        "JCODING_GATEWAY_SOCKET": "",
    }
    if "LD_LIBRARY_PATH" in os.environ:
        environment["LD_LIBRARY_PATH"] = os.environ["LD_LIBRARY_PATH"]
    return environment


def check_production_entrypoint(gateway_path, fixture, temporary_root):
    markers = fixture["redaction"]["must_not_appear_in_responses_or_logs"]
    for index, case in enumerate(fixture["production_entrypoint_cases"]):
        socket_path = temporary_root / f"production-{index}.sock"
        environment = production_environment(fixture, case)
        environment.update({
            "JCODING_GATEWAY_TTL": "5",
            "JCODING_GATEWAY_REQUESTS": "1",
            "JCODING_GATEWAY_SOCKET": str(socket_path),
        })
        if not case["accepted_startup"]:
            completed = subprocess.run(
                [sys.executable, str(gateway_path)],
                env=environment,
                capture_output=True,
                text=True,
                timeout=5,
                check=False,
            )
            require(completed.returncode != 0,
                    f"invalid production startup unexpectedly succeeded for {case['id']}")
            combined = completed.stdout + "\n" + completed.stderr
            require("allowlisted HTTPS provider origin" in combined,
                    f"production startup failure was not fail-closed for {case['id']}")
            for marker in markers:
                require(marker not in combined,
                        f"credential marker emitted during failed startup {case['id']}")
            continue

        process = subprocess.Popen(
            [sys.executable, str(gateway_path)],
            env=environment,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline and not socket_path.exists():
                require(process.poll() is None, f"production gateway exited before readiness: {case['id']}")
                time.sleep(0.01)
            require(socket_path.exists(), f"production gateway did not create socket: {case['id']}")
            require(stat.S_IMODE(socket_path.stat().st_mode) == 0o600,
                    f"production socket mode is not 0600: {case['id']}")
            wire = (
                "POST /v1/responses HTTP/1.0\r\n"
                "Host: localhost\r\n"
                "Authorization: Bearer wrong-production-token\r\n"
                "Content-Length: 0\r\n\r\n"
            ).encode("utf-8")
            result = send_request(socket_path, wire)
            require(result["status"] == 401,
                    f"production gateway did not reject wrong token: {case['id']}")
            require(b"Run credential required" in result["body"],
                    f"production gateway rejection was not compatible: {case['id']}")
        finally:
            process.terminate()
            try:
                stdout, stderr = process.communicate(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                stdout, stderr = process.communicate(timeout=3)
        combined = stdout + "\n" + stderr
        for marker in markers:
            require(marker not in combined,
                    f"credential marker emitted by production gateway: {case['id']}")


def validate_fixture_shape(fixture):
    require(fixture.get("schema") == "jcoding.model-gateway.contract",
            "unsupported contract schema")
    require(fixture.get("version") == 1, "unsupported contract version")
    for collection in (
        "origin_cases",
        "resolver_cases",
        "production_entrypoint_cases",
        "scenarios",
    ):
        require(isinstance(fixture.get(collection), list) and fixture[collection],
                f"contract fixture has no {collection}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--gateway", required=True)
    parser.add_argument("--fixtures", required=True)
    args = parser.parse_args()

    gateway_path = Path(args.gateway).resolve()
    fixture_path = Path(args.fixtures).resolve()
    fixture = json.loads(fixture_path.read_text(encoding="utf-8"))
    validate_fixture_shape(fixture)
    gateway = load_gateway(gateway_path)

    with tempfile.TemporaryDirectory(prefix="jcoding-gateway-contract-") as directory:
        temporary_root = Path(directory)
        check_origin_cases(gateway, fixture, temporary_root)
        check_resolver_cases(gateway, fixture)
        for index, scenario in enumerate(fixture["scenarios"]):
            run_scenario(gateway, fixture, scenario, temporary_root, index)
        check_production_entrypoint(gateway_path, fixture, temporary_root)

    print(
        "Model gateway contract passed: "
        f"{len(fixture['origin_cases'])} origin, "
        f"{len(fixture['resolver_cases'])} resolver, "
        f"{len(fixture['scenarios'])} scenarios, "
        f"{len(fixture['production_entrypoint_cases'])} production-entrypoint cases"
    )


if __name__ == "__main__":
    main()
