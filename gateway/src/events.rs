use std::io::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlOperation {
    Health,
    Create,
    Revoke,
}

impl ControlOperation {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Create => "create",
            Self::Revoke => "revoke",
        }
    }
}

pub trait EventOutput: Send + Sync {
    fn write_line(&self, line: &str);
}

pub struct StderrEventOutput;

impl EventOutput for StderrEventOutput {
    fn write_line(&self, line: &str) {
        let mut stderr = io::stderr().lock();
        let _ = stderr.write_all(line.as_bytes());
        let _ = stderr.write_all(b"\n");
    }
}

pub struct EventSink {
    output: Box<dyn EventOutput>,
}

impl EventSink {
    pub fn stderr() -> Self {
        Self {
            output: Box::new(StderrEventOutput),
        }
    }

    pub fn with_output(output: Box<dyn EventOutput>) -> Self {
        Self { output }
    }

    pub fn gateway_ready(&self, route_count: usize) {
        self.emit(&format!(
            "{{\"event\":\"gateway_ready\",\"outcome\":\"ready\",\"surface\":\"control\",\"route_count\":{route_count}}}"
        ));
    }

    pub fn gateway_not_ready(&self, reason: &'static str) {
        self.emit(&format!(
            "{{\"event\":\"gateway_not_ready\",\"outcome\":\"not_ready\",\"reason\":\"{reason}\"}}"
        ));
    }

    pub fn control_request(
        &self,
        operation: Option<ControlOperation>,
        outcome: &'static str,
    ) {
        let line = match operation {
            Some(operation) => format!(
                "{{\"event\":\"control_request\",\"operation\":\"{}\",\"outcome\":\"{outcome}\"}}",
                operation.as_str()
            ),
            None => {
                format!("{{\"event\":\"control_request\",\"outcome\":\"{outcome}\"}}")
            }
        };
        self.emit(&line);
    }

    pub fn control_connection(&self, reason: &'static str) {
        self.emit(&format!(
            "{{\"event\":\"control_connection\",\"outcome\":\"failed\",\"reason\":\"{reason}\"}}"
        ));
    }

    pub fn control_saturation(&self) {
        self.emit(
            "{\"event\":\"control_saturation\",\"outcome\":\"rejected\",\"reason\":\"connection_limit\"}",
        );
    }

    pub fn control_shutdown(&self, active_connections: usize, outcome: &'static str) {
        self.emit(&format!(
            "{{\"event\":\"control_shutdown\",\"outcome\":\"{outcome}\",\"active_connections\":{active_connections}}}"
        ));
    }

    fn emit(&self, line: &str) {
        self.output.write_line(line);
    }
}

#[cfg(test)]
mod tests {
    use super::{ControlOperation, EventOutput, EventSink};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Capture {
        lines: Mutex<Vec<String>>,
    }

    impl EventOutput for Capture {
        fn write_line(&self, line: &str) {
            self.lines.lock().unwrap().push(line.to_owned());
        }
    }

    #[test]
    fn events_are_structured_and_allowlist_only_generic_fields() {
        let capture = std::sync::Arc::new(Capture::default());
        struct Shared(std::sync::Arc<Capture>);
        impl EventOutput for Shared {
            fn write_line(&self, line: &str) {
                self.0.write_line(line);
            }
        }
        let sink = EventSink::with_output(Box::new(Shared(std::sync::Arc::clone(&capture))));
        sink.gateway_ready(2);
        sink.control_request(Some(ControlOperation::Create), "ok");
        sink.control_request(None, "invalid_request");
        sink.gateway_not_ready("configuration_invalid_json");
        sink.control_saturation();
        sink.control_shutdown(3, "deadline");
        let lines = capture.lines.lock().unwrap();
        assert_eq!(lines[0], "{\"event\":\"gateway_ready\",\"outcome\":\"ready\",\"surface\":\"control\",\"route_count\":2}");
        assert_eq!(
            lines[1],
            "{\"event\":\"control_request\",\"operation\":\"create\",\"outcome\":\"ok\"}"
        );
        assert_eq!(
            lines[2],
            "{\"event\":\"control_request\",\"outcome\":\"invalid_request\"}"
        );
        assert_eq!(
            lines[3],
            "{\"event\":\"gateway_not_ready\",\"outcome\":\"not_ready\",\"reason\":\"configuration_invalid_json\"}"
        );
        assert_eq!(
            lines[4],
            "{\"event\":\"control_saturation\",\"outcome\":\"rejected\",\"reason\":\"connection_limit\"}"
        );
        assert_eq!(
            lines[5],
            "{\"event\":\"control_shutdown\",\"outcome\":\"deadline\",\"active_connections\":3}"
        );
    }
}
