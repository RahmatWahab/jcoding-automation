use crate::json::{self, JsonValue};
use crate::secrets::{ControlSecret, SecretBytes};
use crate::sys;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
pub const MAX_SOCKET_PATH_BYTES: usize = 256;
pub const MAX_PROVIDER_SECRET_BYTES: usize = 8_192;
pub const MAX_ROUTE_ID_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigError {
    reason: &'static str,
}

impl ConfigError {
    pub(crate) const fn new(reason: &'static str) -> Self {
        Self { reason }
    }

    pub fn reason_code(self) -> &'static str {
        self.reason
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.reason)
    }
}

impl std::error::Error for ConfigError {}

pub struct GatewayConfig {
    control_socket: PathBuf,
    data_socket: PathBuf,
    control_secret: ControlSecret,
    routes: BTreeMap<String, ProviderRoute>,
}

#[allow(dead_code)]
struct ProviderRoute {
    _base_url: String,
    _allowed_hosts: BTreeSet<String>,
    _provider_secret: SecretBytes,
}

impl GatewayConfig {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let bytes = read_config_file(path)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| ConfigError::new("configuration_invalid_json"))?;
        let root = json::parse(text).map_err(|_| ConfigError::new("configuration_invalid_json"))?;
        let fields = root
            .as_object()
            .ok_or_else(|| ConfigError::new("configuration_invalid_shape"))?;
        require_exact_fields(
            fields,
            &[
                "version",
                "control_socket",
                "data_socket",
                "control_secret_file",
                "routes",
            ],
        )?;

        let version = field(fields, "version")?
            .as_i64()
            .ok_or_else(|| ConfigError::new("configuration_invalid_type"))?;
        if version != 1 {
            return Err(ConfigError::new("configuration_unsupported_version"));
        }

        let control_socket = parse_socket_path(string_field(fields, "control_socket")?)?;
        let data_socket = parse_socket_path(string_field(fields, "data_socket")?)?;
        if control_socket == data_socket {
            return Err(ConfigError::new("socket_paths_overlap"));
        }
        validate_control_parent(&control_socket)?;

        let control_secret_file = parse_secret_path(string_field(fields, "control_secret_file")?)?;
        let control_secret = load_control_secret(&control_secret_file)?;

        let routes_value = field(fields, "routes")?;
        let route_entries = routes_value
            .as_object()
            .ok_or_else(|| ConfigError::new("configuration_invalid_type"))?;
        if route_entries.is_empty() {
            return Err(ConfigError::new("routes_empty"));
        }

        let mut routes = BTreeMap::new();
        for (route_id, value) in route_entries {
            validate_route_id(route_id)?;
            let route = parse_provider_route(value)?;
            routes.insert(route_id.clone(), route);
        }

        Ok(Self {
            control_socket,
            data_socket,
            control_secret,
            routes,
        })
    }

    pub fn control_socket(&self) -> &Path {
        &self.control_socket
    }

    pub fn data_socket(&self) -> &Path {
        &self.data_socket
    }

    pub fn route_ids(&self) -> BTreeSet<String> {
        self.routes.keys().cloned().collect()
    }

    pub fn route_count(&self) -> usize {
        self.routes.len()
    }

    pub(crate) fn authenticate_control(&self, credential: &str) -> bool {
        self.control_secret.matches(credential)
    }
}

pub(crate) fn validate_control_parent(socket: &Path) -> Result<(), ConfigError> {
    let parent = socket
        .parent()
        .ok_or_else(|| ConfigError::new("control_parent_invalid"))?;
    let metadata =
        fs::symlink_metadata(parent).map_err(|_| ConfigError::new("control_parent_unavailable"))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
        return Err(ConfigError::new("control_parent_not_directory"));
    }
    if metadata.uid() != sys::effective_uid() {
        return Err(ConfigError::new("control_parent_owner_mismatch"));
    }
    if metadata.permissions().mode() & 0o7777 != 0o700 {
        return Err(ConfigError::new("control_parent_mode_invalid"));
    }
    Ok(())
}

fn read_config_file(path: &Path) -> Result<Vec<u8>, ConfigError> {
    match read_file_limited(path, MAX_CONFIG_BYTES) {
        Ok(bytes) => Ok(bytes),
        Err(FileReadError::TooLarge) => Err(ConfigError::new("configuration_too_large")),
        Err(FileReadError::Unavailable) => Err(ConfigError::new("configuration_unavailable")),
    }
}

fn parse_provider_route(value: &JsonValue) -> Result<ProviderRoute, ConfigError> {
    let fields = value
        .as_object()
        .ok_or_else(|| ConfigError::new("route_invalid_shape"))?;
    require_exact_fields(
        fields,
        &["base_url", "allowed_hosts", "provider_secret_file"],
    )
    .map_err(|_| ConfigError::new("route_invalid_fields"))?;

    let base_url = string_field(fields, "base_url")?;
    let base_host = validate_https_base_url(base_url)?;

    let allowed_values = match field(fields, "allowed_hosts")? {
        JsonValue::Array(values) if !values.is_empty() => values,
        _ => return Err(ConfigError::new("route_allowed_hosts_invalid")),
    };
    let mut allowed_hosts = BTreeSet::new();
    for value in allowed_values {
        let host = value
            .as_str()
            .ok_or_else(|| ConfigError::new("route_allowed_hosts_invalid"))?;
        if !is_valid_hostname(host) || !allowed_hosts.insert(host.to_owned()) {
            return Err(ConfigError::new("route_allowed_hosts_invalid"));
        }
    }
    if !allowed_hosts.contains(base_host) {
        return Err(ConfigError::new("route_base_host_not_allowed"));
    }

    let secret_path = parse_secret_path(string_field(fields, "provider_secret_file")?)?;
    let secret = load_provider_secret(&secret_path)?;

    Ok(ProviderRoute {
        _base_url: base_url.to_owned(),
        _allowed_hosts: allowed_hosts,
        _provider_secret: secret,
    })
}

fn parse_socket_path(value: &str) -> Result<PathBuf, ConfigError> {
    if value.is_empty()
        || value.len() > MAX_SOCKET_PATH_BYTES
        || value.contains('\0')
        || value
            .split('/')
            .any(|segment| segment == "." || segment == "..")
        || value.contains("//")
    {
        return Err(ConfigError::new("socket_path_invalid"));
    }
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(ConfigError::new("socket_path_not_absolute"));
    }
    Ok(path)
}

fn parse_secret_path(value: &str) -> Result<PathBuf, ConfigError> {
    if value.is_empty() || value.contains('\0') {
        return Err(ConfigError::new("secret_path_invalid"));
    }
    Ok(PathBuf::from(value))
}

fn validate_route_id(route_id: &str) -> Result<(), ConfigError> {
    if route_id.is_empty() || route_id.len() > MAX_ROUTE_ID_BYTES || !route_id.is_ascii() {
        return Err(ConfigError::new("route_id_invalid"));
    }
    Ok(())
}

fn validate_https_base_url(value: &str) -> Result<&str, ConfigError> {
    let remainder = value
        .strip_prefix("https://")
        .ok_or_else(|| ConfigError::new("route_base_url_not_https"))?;
    if remainder.is_empty()
        || remainder.bytes().any(|byte| {
            byte.is_ascii_control()
                || byte.is_ascii_whitespace()
                || matches!(byte, b'?' | b'#' | b'@')
        })
    {
        return Err(ConfigError::new("route_base_url_invalid"));
    }

    let authority_end = remainder.find('/').unwrap_or(remainder.len());
    let authority = &remainder[..authority_end];
    let host = if let Some((host, port)) = authority.rsplit_once(':') {
        if port != "443" {
            return Err(ConfigError::new("route_base_url_port_invalid"));
        }
        host
    } else {
        authority
    };
    if !is_valid_hostname(host) {
        return Err(ConfigError::new("route_base_url_host_invalid"));
    }
    Ok(host)
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host != host.to_ascii_lowercase() {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

fn load_control_secret(path: &Path) -> Result<ControlSecret, ConfigError> {
    let bytes =
        read_file_limited(path, 65).map_err(|_| ConfigError::new("control_secret_invalid"))?;
    ControlSecret::from_hex_file_bytes(&bytes)
        .ok_or_else(|| ConfigError::new("control_secret_invalid"))
}

fn load_provider_secret(path: &Path) -> Result<SecretBytes, ConfigError> {
    let bytes = match read_file_limited(path, MAX_PROVIDER_SECRET_BYTES) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        Ok(_) | Err(FileReadError::TooLarge) | Err(FileReadError::Unavailable) => {
            return Err(ConfigError::new("provider_secret_invalid"));
        }
    };
    Ok(SecretBytes::new(bytes))
}

enum FileReadError {
    Unavailable,
    TooLarge,
}

fn read_file_limited(path: &Path, limit: usize) -> Result<Vec<u8>, FileReadError> {
    let file = File::open(path).map_err(|_| FileReadError::Unavailable)?;
    let metadata = file.metadata().map_err(|_| FileReadError::Unavailable)?;
    if metadata.is_dir() {
        return Err(FileReadError::Unavailable);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FileReadError::Unavailable)?;
    if bytes.len() > limit {
        return Err(FileReadError::TooLarge);
    }
    Ok(bytes)
}

fn require_exact_fields(
    fields: &[(String, JsonValue)],
    expected: &[&str],
) -> Result<(), ConfigError> {
    if fields
        .iter()
        .any(|(name, _)| !expected.contains(&name.as_str()))
    {
        return Err(ConfigError::new("configuration_unknown_field"));
    }
    if expected
        .iter()
        .any(|name| !fields.iter().any(|(field_name, _)| field_name == name))
    {
        return Err(ConfigError::new("configuration_missing_field"));
    }
    Ok(())
}

fn field<'a>(fields: &'a [(String, JsonValue)], name: &str) -> Result<&'a JsonValue, ConfigError> {
    fields
        .iter()
        .find_map(|(field_name, value)| (field_name == name).then_some(value))
        .ok_or_else(|| ConfigError::new("configuration_missing_field"))
}

fn string_field<'a>(fields: &'a [(String, JsonValue)], name: &str) -> Result<&'a str, ConfigError> {
    field(fields, name)?
        .as_str()
        .ok_or_else(|| ConfigError::new("configuration_invalid_type"))
}

#[cfg(test)]
mod tests {
    use super::GatewayConfig;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "jcoding-gateway-config-{}-{id}",
                std::process::id()
            ));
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

    fn write_valid_fixture(directory: &TestDirectory) -> (PathBuf, String) {
        let control_secret = "0123456789abcdef".repeat(4);
        let control_secret_path = directory.path().join("control-token");
        fs::write(&control_secret_path, format!("{control_secret}\n")).unwrap();
        let provider_secret_path = directory.path().join("provider-key");
        let provider_secret = "provider-secret-sentinel".to_owned();
        fs::write(&provider_secret_path, &provider_secret).unwrap();

        let control_socket = directory.path().join("control.sock");
        let data_socket = directory.path().join("data.sock");
        let config_path = directory.path().join("config.json");
        let config = format!(
            r#"{{
  "version": 1,
  "control_socket": {:?},
  "data_socket": {:?},
  "control_secret_file": {:?},
  "routes": {{
    "primary": {{
      "base_url": "https://api.example.invalid/v1",
      "allowed_hosts": ["api.example.invalid"],
      "provider_secret_file": {:?}
    }}
  }}
}}"#,
            control_socket.to_string_lossy(),
            data_socket.to_string_lossy(),
            control_secret_path.to_string_lossy(),
            provider_secret_path.to_string_lossy()
        );
        fs::write(&config_path, config).unwrap();
        (config_path, format!("{control_secret}\n"))
    }

    #[test]
    fn valid_configuration_loads_and_keeps_secrets_out_of_accessors() {
        let directory = TestDirectory::new();
        let (config_path, secret) = write_valid_fixture(&directory);
        let config = GatewayConfig::load(&config_path).unwrap();
        assert_eq!(config.route_count(), 1);
        assert_eq!(
            config.route_ids().into_iter().collect::<Vec<_>>(),
            vec!["primary"]
        );
        assert!(config.control_socket().is_absolute());
        assert!(config.data_socket().is_absolute());
        assert!(config.authenticate_control(secret.trim_end()));
        assert!(!config.authenticate_control(&secret));
    }

    #[test]
    fn rejects_unsafe_socket_paths_and_control_parent_metadata() {
        let directory = TestDirectory::new();
        let (config_path, _) = write_valid_fixture(&directory);
        let valid = fs::read_to_string(&config_path).unwrap();

        let relative = valid.replace(
            directory
                .path()
                .join("control.sock")
                .to_string_lossy()
                .as_ref(),
            "relative.sock",
        );
        fs::write(&config_path, relative).unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "socket_path_not_absolute"
        );

        let overlapping = valid.replace(
            directory
                .path()
                .join("data.sock")
                .to_string_lossy()
                .as_ref(),
            directory
                .path()
                .join("control.sock")
                .to_string_lossy()
                .as_ref(),
        );
        fs::write(&config_path, overlapping).unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "socket_paths_overlap"
        );

        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&config_path, &valid).unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "control_parent_mode_invalid"
        );

        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o1700)).unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "control_parent_mode_invalid"
        );
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let linked_parent = directory.path().join("linked-parent");
        std::os::unix::fs::symlink(directory.path(), &linked_parent).unwrap();
        let linked_socket = linked_parent.join("control.sock");
        fs::write(
            &config_path,
            valid.replace(
                directory
                    .path()
                    .join("control.sock")
                    .to_string_lossy()
                    .as_ref(),
                linked_socket.to_string_lossy().as_ref(),
            ),
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "control_parent_not_directory"
        );
    }

    #[test]
    fn rejects_non_https_and_non_allowlisted_routes() {
        let directory = TestDirectory::new();
        let (config_path, _) = write_valid_fixture(&directory);
        let valid = fs::read_to_string(&config_path).unwrap();

        fs::write(
            &config_path,
            valid.replace(
                "https://api.example.invalid/v1",
                "http://api.example.invalid/v1",
            ),
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "route_base_url_not_https"
        );

        fs::write(
            &config_path,
            valid.replace(
                r#""allowed_hosts": ["api.example.invalid"]"#,
                r#""allowed_hosts": ["other.example.invalid"]"#,
            ),
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "route_base_host_not_allowed"
        );

        fs::write(
            &config_path,
            valid.replace(
                r#""allowed_hosts": ["api.example.invalid"]"#,
                r#""allowed_hosts": ["api.example.invalid", "api.example.invalid"]"#,
            ),
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "route_allowed_hosts_invalid"
        );
    }

    #[test]
    fn rejects_missing_oversized_duplicate_unknown_and_malformed_configuration() {
        let directory = TestDirectory::new();
        let (config_path, _) = write_valid_fixture(&directory);
        let valid = fs::read_to_string(&config_path).unwrap();

        fs::write(
            &config_path,
            valid.replace(r#""version": 1,"#, r#""version": true,"#),
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "configuration_invalid_type"
        );

        fs::write(
            &config_path,
            valid.replace(r#""version": 1,"#, r#""version": 1, "extra": 0,"#),
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "configuration_unknown_field"
        );

        let missing_field = valid
            .lines()
            .filter(|line| !line.contains("\"data_socket\""))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&config_path, missing_field).unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "configuration_missing_field"
        );

        fs::write(
            &config_path,
            valid.replace(
                r#""allowed_hosts": ["api.example.invalid"]"#,
                r#""allowed_hosts": ["api.example.invalid"], "allowed_hosts": ["api.example.invalid"]"#,
            ),
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "configuration_invalid_json"
        );

        fs::write(&config_path, vec![b' '; super::MAX_CONFIG_BYTES + 1]).unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "configuration_too_large"
        );
    }

    #[test]
    fn rejects_invalid_or_empty_secret_files() {
        let directory = TestDirectory::new();
        let (config_path, _) = write_valid_fixture(&directory);

        fs::write(directory.path().join("control-token"), "not-hex").unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "control_secret_invalid"
        );

        fs::write(directory.path().join("provider-key"), b"").unwrap();
        fs::write(directory.path().join("control-token"), "a".repeat(64)).unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "provider_secret_invalid"
        );

        fs::write(
            directory.path().join("provider-key"),
            vec![b'x'; super::MAX_PROVIDER_SECRET_BYTES + 1],
        )
        .unwrap();
        assert_eq!(
            GatewayConfig::load(&config_path)
                .err()
                .unwrap()
                .reason_code(),
            "provider_secret_invalid"
        );
    }
}
