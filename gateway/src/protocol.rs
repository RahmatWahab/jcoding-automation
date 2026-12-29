use crate::config::{GatewayConfig, MAX_ROUTE_ID_BYTES};
use crate::events::ControlOperation;
use crate::grants::{
    is_valid_model, GrantAuthority, GrantError, GrantRequest, Revocation, MAX_OUTPUT_TOKENS,
    MAX_REQUESTS, MAX_TTL_MS,
};
use crate::json::{self, JsonValue};
use crate::secrets::is_lower_hex_16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub const MAX_CONTROL_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_CONTROL_RESPONSE_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    InvalidRequest,
    UnsupportedVersion,
    Unauthorized,
    InvalidRoute,
    InvalidModel,
    InvalidLimit,
    CapacityExhausted,
    NotReady,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::UnsupportedVersion => "unsupported_version",
            Self::Unauthorized => "unauthorized",
            Self::InvalidRoute => "invalid_route",
            Self::InvalidModel => "invalid_model",
            Self::InvalidLimit => "invalid_limit",
            Self::CapacityExhausted => "capacity_exhausted",
            Self::NotReady => "not_ready",
            Self::Internal => "internal",
        }
    }
}

pub struct DispatchResult {
    body: Vec<u8>,
    operation: Option<ControlOperation>,
    outcome: &'static str,
}

impl DispatchResult {
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn operation(&self) -> Option<ControlOperation> {
        self.operation
    }

    pub fn outcome(&self) -> &'static str {
        self.outcome
    }
}

struct Failure {
    operation: Option<ControlOperation>,
    code: ErrorCode,
}

impl Failure {
    fn before_operation(code: ErrorCode) -> Self {
        Self {
            operation: None,
            code,
        }
    }

    fn after_operation(operation: ControlOperation, code: ErrorCode) -> Self {
        Self {
            operation: Some(operation),
            code,
        }
    }
}

pub fn handle_frame(
    frame: &[u8],
    config: &GatewayConfig,
    authority: &Mutex<GrantAuthority>,
    shutdown_requested: &AtomicBool,
) -> DispatchResult {
    if frame.len() > MAX_CONTROL_REQUEST_BYTES {
        return error_result(None, ErrorCode::InvalidRequest);
    }

    match dispatch(frame, config, authority, shutdown_requested) {
        Ok((operation, body)) => DispatchResult {
            body: finish_response(&body),
            operation: Some(operation),
            outcome: "ok",
        },
        Err(failure) => error_result(failure.operation, failure.code),
    }
}

pub(crate) fn error_response(code: ErrorCode) -> Vec<u8> {
    finish_response(&format!(
        "{{\"version\":1,\"ok\":false,\"code\":\"{}\"}}",
        code.as_str()
    ))
}

fn error_result(operation: Option<ControlOperation>, code: ErrorCode) -> DispatchResult {
    DispatchResult {
        body: error_response(code),
        operation,
        outcome: code.as_str(),
    }
}

fn dispatch(
    frame: &[u8],
    config: &GatewayConfig,
    authority: &Mutex<GrantAuthority>,
    shutdown_requested: &AtomicBool,
) -> Result<(ControlOperation, String), Failure> {
    let text = std::str::from_utf8(frame)
        .map_err(|_| Failure::before_operation(ErrorCode::InvalidRequest))?;
    let root =
        json::parse(text).map_err(|_| Failure::before_operation(ErrorCode::InvalidRequest))?;
    let fields = root
        .as_object()
        .ok_or_else(|| Failure::before_operation(ErrorCode::InvalidRequest))?;

    let version = fields
        .iter()
        .find_map(|(name, value)| (name == "version").then_some(value))
        .and_then(JsonValue::as_i64)
        .ok_or_else(|| Failure::before_operation(ErrorCode::InvalidRequest))?;
    if version != 1 {
        return Err(Failure::before_operation(ErrorCode::UnsupportedVersion));
    }

    let operation_name = string_field(fields, "operation")
        .ok_or_else(|| Failure::before_operation(ErrorCode::InvalidRequest))?;
    let operation = match operation_name {
        "health" => ControlOperation::Health,
        "create" => ControlOperation::Create,
        "revoke" => ControlOperation::Revoke,
        _ => return Err(Failure::before_operation(ErrorCode::InvalidRequest)),
    };

    match operation {
        ControlOperation::Health => dispatch_health(fields, operation, shutdown_requested),
        ControlOperation::Create => {
            dispatch_create(fields, operation, config, authority, shutdown_requested)
        }
        ControlOperation::Revoke => {
            dispatch_revoke(fields, operation, config, authority, shutdown_requested)
        }
    }
}

fn dispatch_health(
    fields: &[(String, JsonValue)],
    operation: ControlOperation,
    shutdown_requested: &AtomicBool,
) -> Result<(ControlOperation, String), Failure> {
    if !has_exact_fields(fields, &["version", "operation"]) {
        return Err(Failure::after_operation(
            operation,
            ErrorCode::InvalidRequest,
        ));
    }
    if shutdown_requested.load(Ordering::SeqCst) {
        return Err(Failure::after_operation(operation, ErrorCode::NotReady));
    }
    Ok((
        operation,
        "{\"version\":1,\"ok\":true,\"ready\":true,\"surface\":\"control\"}".to_owned(),
    ))
}

fn dispatch_create(
    fields: &[(String, JsonValue)],
    operation: ControlOperation,
    config: &GatewayConfig,
    authority: &Mutex<GrantAuthority>,
    shutdown_requested: &AtomicBool,
) -> Result<(ControlOperation, String), Failure> {
    if !has_exact_fields(
        fields,
        &[
            "version",
            "operation",
            "control_token",
            "route",
            "model",
            "ttl_ms",
            "max_requests",
            "max_output_tokens",
        ],
    ) {
        return Err(Failure::after_operation(
            operation,
            ErrorCode::InvalidRequest,
        ));
    }
    if shutdown_requested.load(Ordering::SeqCst) {
        return Err(Failure::after_operation(operation, ErrorCode::NotReady));
    }

    let control_token = string_field(fields, "control_token")
        .ok_or_else(|| Failure::after_operation(operation, ErrorCode::InvalidRequest))?;
    if !config.authenticate_control(control_token) {
        return Err(Failure::after_operation(operation, ErrorCode::Unauthorized));
    }

    let route = string_field(fields, "route")
        .ok_or_else(|| Failure::after_operation(operation, ErrorCode::InvalidRequest))?;
    if route.is_empty() || route.len() > MAX_ROUTE_ID_BYTES || !route.is_ascii() {
        return Err(Failure::after_operation(operation, ErrorCode::InvalidRoute));
    }

    let model = string_field(fields, "model")
        .ok_or_else(|| Failure::after_operation(operation, ErrorCode::InvalidRequest))?;
    if !is_valid_model(model) {
        return Err(Failure::after_operation(operation, ErrorCode::InvalidModel));
    }

    let ttl_ms = bounded_integer_field(fields, "ttl_ms", 1, MAX_TTL_MS, operation)?;
    let max_requests = bounded_integer_field(
        fields,
        "max_requests",
        1,
        u64::from(MAX_REQUESTS),
        operation,
    )?;
    let max_output_tokens = bounded_integer_field(
        fields,
        "max_output_tokens",
        1,
        u64::from(MAX_OUTPUT_TOKENS),
        operation,
    )?;

    let mut authority = authority
        .lock()
        .map_err(|_| Failure::after_operation(operation, ErrorCode::Internal))?;
    let created = authority
        .create(GrantRequest {
            route: route.to_owned(),
            model: model.to_owned(),
            ttl_ms,
            max_requests: max_requests as u32,
            max_output_tokens: max_output_tokens as u32,
        })
        .map_err(|error| grant_error(operation, error))?;

    let data_socket = config
        .data_socket()
        .to_str()
        .ok_or_else(|| Failure::after_operation(operation, ErrorCode::Internal))?;
    let mut body = String::from("{\"version\":1,\"ok\":true,\"grant_id\":");
    json::write_quoted(&mut body, created.grant_id());
    body.push_str(",\"run_token\":");
    json::write_quoted(&mut body, created.run_token());
    body.push_str(",\"data_endpoint\":{\"transport\":\"unix_http\",\"socket\":");
    json::write_quoted(&mut body, data_socket);
    body.push_str(",\"paths\":[\"/v1/responses\",\"/v1/responses/compact\"]}}");
    Ok((operation, body))
}

fn dispatch_revoke(
    fields: &[(String, JsonValue)],
    operation: ControlOperation,
    config: &GatewayConfig,
    authority: &Mutex<GrantAuthority>,
    shutdown_requested: &AtomicBool,
) -> Result<(ControlOperation, String), Failure> {
    if !has_exact_fields(
        fields,
        &["version", "operation", "control_token", "grant_id"],
    ) {
        return Err(Failure::after_operation(
            operation,
            ErrorCode::InvalidRequest,
        ));
    }
    if shutdown_requested.load(Ordering::SeqCst) {
        return Err(Failure::after_operation(operation, ErrorCode::NotReady));
    }

    let control_token = string_field(fields, "control_token")
        .ok_or_else(|| Failure::after_operation(operation, ErrorCode::InvalidRequest))?;
    if !config.authenticate_control(control_token) {
        return Err(Failure::after_operation(operation, ErrorCode::Unauthorized));
    }

    let grant_id = string_field(fields, "grant_id")
        .ok_or_else(|| Failure::after_operation(operation, ErrorCode::InvalidRequest))?;
    if !is_lower_hex_16(grant_id) {
        return Err(Failure::after_operation(
            operation,
            ErrorCode::InvalidRequest,
        ));
    }

    let mut authority = authority
        .lock()
        .map_err(|_| Failure::after_operation(operation, ErrorCode::Internal))?;
    let result = match authority.revoke(grant_id) {
        Revocation::Revoked => "revoked",
        Revocation::NotFound => "not_found",
    };
    Ok((
        operation,
        format!("{{\"version\":1,\"ok\":true,\"result\":\"{result}\"}}"),
    ))
}

fn grant_error(operation: ControlOperation, error: GrantError) -> Failure {
    let code = match error {
        GrantError::InvalidRoute => ErrorCode::InvalidRoute,
        GrantError::InvalidModel => ErrorCode::InvalidModel,
        GrantError::InvalidPolicy => ErrorCode::InvalidLimit,
        GrantError::CapacityExhausted => ErrorCode::CapacityExhausted,
        GrantError::RandomUnavailable | GrantError::IdentifierExhausted => ErrorCode::Internal,
    };
    Failure::after_operation(operation, code)
}

fn bounded_integer_field(
    fields: &[(String, JsonValue)],
    name: &str,
    minimum: u64,
    maximum: u64,
    operation: ControlOperation,
) -> Result<u64, Failure> {
    let value = field(fields, name)
        .and_then(JsonValue::as_i64)
        .ok_or_else(|| Failure::after_operation(operation, ErrorCode::InvalidRequest))?;
    let value = u64::try_from(value)
        .map_err(|_| Failure::after_operation(operation, ErrorCode::InvalidLimit))?;
    if !(minimum..=maximum).contains(&value) {
        return Err(Failure::after_operation(operation, ErrorCode::InvalidLimit));
    }
    Ok(value)
}

fn has_exact_fields(fields: &[(String, JsonValue)], expected: &[&str]) -> bool {
    !(fields
        .iter()
        .any(|(name, _)| !expected.contains(&name.as_str()))
        || expected
            .iter()
            .any(|name| !fields.iter().any(|(field_name, _)| field_name == name)))
}

fn field<'a>(fields: &'a [(String, JsonValue)], name: &str) -> Option<&'a JsonValue> {
    fields
        .iter()
        .find_map(|(field_name, value)| (field_name == name).then_some(value))
}

fn string_field<'a>(fields: &'a [(String, JsonValue)], name: &str) -> Option<&'a str> {
    field(fields, name).and_then(JsonValue::as_str)
}

fn finish_response(body: &str) -> Vec<u8> {
    assert!(
        body.len() < MAX_CONTROL_RESPONSE_BYTES,
        "control response exceeded fixed bound"
    );
    let mut response = Vec::with_capacity(body.len() + 1);
    response.extend_from_slice(body.as_bytes());
    response.push(b'\n');
    response
}
