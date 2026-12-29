use std::fmt;
use std::hint::black_box;

pub const CONTROL_SECRET_BYTES: usize = 32;
pub const RUN_TOKEN_BYTES: usize = 32;

pub struct ControlSecret([u8; CONTROL_SECRET_BYTES]);

impl ControlSecret {
    pub fn from_hex_file_bytes(bytes: &[u8]) -> Option<Self> {
        let encoded = if bytes.len() == 65 && bytes.last() == Some(&b'\n') {
            &bytes[..64]
        } else if bytes.len() == 64 {
            bytes
        } else {
            return None;
        };
        decode_lower_hex_32(encoded).map(Self)
    }

    pub fn matches(&self, candidate: &str) -> bool {
        decode_lower_hex_32(candidate.as_bytes())
            .is_some_and(|value| constant_time_eq(&self.0, &value))
    }
}

impl Drop for ControlSecret {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl fmt::Debug for ControlSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ControlSecret([REDACTED])")
    }
}

pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretBytes([REDACTED])")
    }
}

pub fn encode_lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let high = usize::from(byte >> 4);
        let low = usize::from(byte & 0x0f);
        output.push(char::from(DIGITS[high]));
        output.push(char::from(DIGITS[low]));
    }
    output
}

pub fn decode_lower_hex_32(encoded: &[u8]) -> Option<[u8; 32]> {
    if encoded.len() != 64 {
        return None;
    }
    let mut output = [0_u8; 32];
    for index in 0..32 {
        let high = decode_nibble(encoded[index * 2])?;
        let low = decode_nibble(encoded[index * 2 + 1])?;
        output[index] = (high << 4) | low;
    }
    Some(output)
}

fn decode_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (left_byte, right_byte) in left.iter().zip(right) {
        difference |= left_byte ^ right_byte;
    }
    black_box(difference) == 0
}

pub fn is_lower_hex_32(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_lower_hex_16(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::{
        constant_time_eq, decode_lower_hex_32, encode_lower_hex, is_lower_hex_16, is_lower_hex_32,
        ControlSecret, SecretBytes,
    };

    #[test]
    fn control_secret_accepts_exact_hex_and_one_optional_lf() {
        let encoded = "0123456789abcdef".repeat(4);
        let secret = ControlSecret::from_hex_file_bytes(encoded.as_bytes()).unwrap();
        assert!(secret.matches(&encoded));
        assert_eq!(format!("{secret:?}"), "ControlSecret([REDACTED])");
        assert_eq!(
            format!("{:?}", SecretBytes::new(b"secret".to_vec())),
            "SecretBytes([REDACTED])"
        );
        let with_lf = format!("{encoded}\n");
        let lf_secret = ControlSecret::from_hex_file_bytes(with_lf.as_bytes()).unwrap();
        assert!(lf_secret.matches(&encoded));
        assert!(ControlSecret::from_hex_file_bytes(format!("{encoded}\n\n").as_bytes()).is_none());
        assert!(ControlSecret::from_hex_file_bytes(format!("{encoded}\r\n").as_bytes()).is_none());
        assert!(ControlSecret::from_hex_file_bytes(encoded.to_uppercase().as_bytes()).is_none());
    }

    #[test]
    fn control_secret_rejects_wrong_credentials_in_fixed_size_comparison() {
        let encoded = "a".repeat(64);
        let secret = ControlSecret::from_hex_file_bytes(encoded.as_bytes()).unwrap();
        assert!(!secret.matches(&"b".repeat(64)));
        assert!(!secret.matches("short"));
    }

    #[test]
    fn hex_round_trip_and_format_checks_are_exact() {
        let bytes: Vec<u8> = (0..32).collect();
        let encoded = encode_lower_hex(&bytes);
        assert_eq!(
            decode_lower_hex_32(encoded.as_bytes()),
            Some(bytes.try_into().unwrap())
        );
        assert!(is_lower_hex_32(&encoded));
        assert!(is_lower_hex_16(&encoded[..32]));
        assert!(!is_lower_hex_32(&encoded.to_uppercase()));
        assert!(constant_time_eq(&[1, 2, 3], &[1, 2, 3]));
        assert!(!constant_time_eq(&[1, 2, 3], &[1, 2, 4]));
        assert!(!constant_time_eq(&[1], &[1, 2]));
    }
}
