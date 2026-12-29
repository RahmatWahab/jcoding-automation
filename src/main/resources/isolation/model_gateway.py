"""Controller-side Responses gateway. Secrets never cross the Unix socket boundary."""
import dataclasses
import hmac
import http.client
import http.server
import ipaddress
import json
import os
import socket
import socketserver
import ssl
import threading
import time
import urllib.parse

MAX_BODY = 8 * 1024 * 1024
MAX_RESPONSE = 32 * 1024 * 1024
MAX_CONNECTIONS = 8
CONNECTION_TIMEOUT = 30


@dataclasses.dataclass(frozen=True)
class GatewayConfig:
    """Immutable per-run policy loaded only by the trusted controller."""

    run_token: str
    provider_secret: str
    model: str
    base_url: urllib.parse.SplitResult
    allowed_hosts: tuple
    ttl_seconds: int
    max_requests: int
    max_output_tokens: int
    socket_path: str
    max_body_bytes: int = MAX_BODY

    def __post_init__(self):
        base = self.base_url
        if (base.scheme != 'https' or base.hostname not in self.allowed_hosts
                or base.username or base.password or base.query or base.fragment):
            raise ValueError('Gateway requires an allowlisted HTTPS provider origin')

    @classmethod
    def from_environment(cls, environment=None):
        env = os.environ if environment is None else environment
        run_token = env.pop('JCODING_GATEWAY_TOKEN')
        provider_secret = env.pop('JCODING_PROVIDER_SECRET')
        allowed_hosts = json.loads(env['JCODING_GATEWAY_HOSTS'])
        if not isinstance(allowed_hosts, list) or not all(isinstance(host, str) for host in allowed_hosts):
            raise ValueError('Gateway requires an allowlisted HTTPS provider origin')
        return cls(
            run_token=run_token,
            provider_secret=provider_secret,
            model=env['JCODING_GATEWAY_MODEL'],
            base_url=urllib.parse.urlsplit(env['JCODING_GATEWAY_UPSTREAM']),
            allowed_hosts=tuple(allowed_hosts),
            ttl_seconds=int(env['JCODING_GATEWAY_TTL']),
            max_requests=int(env['JCODING_GATEWAY_REQUESTS']),
            max_output_tokens=int(env['JCODING_GATEWAY_OUTPUT']),
            socket_path=env['JCODING_GATEWAY_SOCKET'],
        )


class GrantState:
    """Bounded in-memory authority for one run token."""

    def __init__(self, config, clock=time.monotonic):
        self.config = config
        self.clock = clock
        self.deadline = clock() + config.ttl_seconds
        self.calls = 0
        self.lock = threading.Lock()

    def expired(self):
        return self.clock() >= self.deadline

    def reserve(self):
        with self.lock:
            if self.expired() or self.calls >= self.config.max_requests:
                return False
            self.calls += 1  # A failed or uncertain attempt consumes its reservation.
            return True

    def upstream_timeout(self):
        return max(1, min(300, int(self.deadline - self.clock())))


class PinnedHTTPS(http.client.HTTPSConnection):
    def connect(self):
        addresses = socket.getaddrinfo(self.host, self.port, type=socket.SOCK_STREAM)
        if not addresses or any(not ipaddress.ip_address(a[4][0]).is_global for a in addresses):
            raise ValueError('Provider resolved to a non-public address')
        family, socktype, proto, _, address = addresses[0]
        raw = socket.socket(family, socktype, proto)
        raw.settimeout(self.timeout)
        try:
            raw.connect(address)
            self.sock = ssl.create_default_context().wrap_socket(raw, server_hostname=self.host)
        except BaseException:
            raw.close()
            raise


def validate_payload(body, config, compact=False):
    if not isinstance(body, dict) or body.get('model') != config.model:
        raise ValueError('Model outside run scope')
    for tool in body.get('tools', []):
        if not isinstance(tool, dict) or tool.get('type') not in ('function', 'custom'):
            raise ValueError('Hosted tools are outside run scope')

    def check(value):
        if isinstance(value, dict):
            for key, item in value.items():
                if key in ('file_url', 'image_url') and isinstance(item, str) and not item.startswith('data:'):
                    raise ValueError('Remote media fetching is outside run scope')
                check(item)
        elif isinstance(value, list):
            for item in value:
                check(item)
    check(body)
    if not compact:
        requested = body.get('max_output_tokens', config.max_output_tokens)
        if not isinstance(requested, int) or isinstance(requested, bool) or requested < 1:
            raise ValueError('Invalid output ceiling')
        body['max_output_tokens'] = min(requested, config.max_output_tokens)
        body['store'] = False
        body.pop('background', None)
    return body


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'

    def log_message(self, *_):
        pass

    @property
    def gateway(self):
        return self.server.gateway

    def body(self):
        if self.headers.get('Transfer-Encoding'):
            if self.headers.get('Transfer-Encoding').lower() != 'chunked' or self.headers.get('Content-Length'):
                raise ValueError('Ambiguous framing')
            result = bytearray()
            while True:
                line = self.rfile.readline(128)
                size = int(line.strip(), 16)
                if size < 0 or len(result) + size > self.gateway.config.max_body_bytes:
                    raise ValueError('Request body exceeds limit')
                if size == 0:
                    if self.rfile.readline(8192) != b'\r\n':
                        raise ValueError('Trailers unsupported')
                    return bytes(result)
                chunk = self.rfile.read(size)
                if len(chunk) != size or self.rfile.read(2) != b'\r\n':
                    raise ValueError('Incomplete request')
                result.extend(chunk)
        length = int(self.headers.get('Content-Length', '-1'))
        if not 0 <= length <= self.gateway.config.max_body_bytes:
            raise ValueError('Invalid request length')
        result = self.rfile.read(length)
        if len(result) != length:
            raise ValueError('Incomplete request')
        return result

    def do_POST(self):
        if self.path not in ('/v1/responses', '/v1/responses/compact'):
            self.send_error(403, 'Operation outside run scope')
            return
        config = self.gateway.config
        if not hmac.compare_digest(self.headers.get('Authorization', ''), 'Bearer ' + config.run_token):
            self.send_error(401, 'Run credential required')
            return
        upstream = None
        try:
            payload = validate_payload(json.loads(self.body()), config, self.path.endswith('/compact'))
            if not self.gateway.reserve():
                self.send_error(429, 'Run grant exhausted or expired')
                return
            timeout = self.gateway.upstream_timeout()
            upstream = self.server.upstream_factory(config.base_url.hostname, config.base_url.port or 443,
                                                    timeout=timeout)
            path = config.base_url.path.rstrip('/') + self.path.removeprefix('/v1')
            upstream.request('POST', path, json.dumps(payload).encode(), {
                'Authorization': 'Bearer ' + config.provider_secret, 'Content-Type': 'application/json',
                'Accept': 'text/event-stream, application/json',
            })
            response = upstream.getresponse()
            # No redirects, provider credentials, cookies or arbitrary headers forwarded.
            if 300 <= response.status < 400:
                self.send_error(502, 'Provider redirects forbidden')
                return
            self.send_response(response.status)
            self.send_header('Content-Type', response.getheader('Content-Type', 'application/json'))
            self.send_header('Connection', 'close')
            self.end_headers()
            total = 0
            while not self.gateway.expired():
                chunk = response.read1(8192)
                if not chunk:
                    break
                total += len(chunk)
                if total > MAX_RESPONSE:
                    break
                self.wfile.write(chunk)
                self.wfile.flush()
        except (ValueError, KeyError, TypeError):
            self.send_error(400, 'Invalid scoped model request')
        except (OSError, http.client.HTTPException):
            self.close_connection = True
        finally:
            if upstream:
                upstream.close()


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True

    def __init__(self, socket_path, config, upstream_factory=PinnedHTTPS, clock=time.monotonic):
        self.gateway = GrantState(config, clock=clock)
        self.upstream_factory = upstream_factory
        self.slots = threading.BoundedSemaphore(MAX_CONNECTIONS)
        super().__init__(socket_path, Handler)

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            request.close()
            return
        request.settimeout(CONNECTION_TIMEOUT)
        try:
            super().process_request(request, client_address)
        except BaseException:
            self.slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()

    def handle_error(self, *_):
        pass


def serve(config, upstream_factory=PinnedHTTPS, clock=time.monotonic):
    with Server(config.socket_path, config, upstream_factory=upstream_factory, clock=clock) as server:
        os.chmod(config.socket_path, 0o600)
        server.timeout = 0.5
        while not server.gateway.expired():
            server.handle_request()


def main():
    serve(GatewayConfig.from_environment())


if __name__ == '__main__':
    main()
