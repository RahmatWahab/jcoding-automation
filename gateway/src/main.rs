use jcoding_gateway::config::GatewayConfig;
use jcoding_gateway::events::EventSink;
use jcoding_gateway::grants::{GrantAuthority, MonotonicClock, OsRandom};
use jcoding_gateway::server::start_control_server;
use jcoding_gateway::shutdown;
use std::env;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

fn main() {
    process::exit(run());
}

fn run() -> i32 {
    let events = Arc::new(EventSink::stderr());
    let config_path = match parse_config_argument() {
        Ok(path) => path,
        Err(()) => {
            events.gateway_not_ready("invalid_arguments");
            return 2;
        }
    };
    let config = match GatewayConfig::load(&config_path) {
        Ok(config) => config,
        Err(error) => {
            events.gateway_not_ready(error.reason_code());
            return 1;
        }
    };
    let random = match OsRandom::open() {
        Ok(random) => random,
        Err(_) => {
            events.gateway_not_ready("random_unavailable");
            return 1;
        }
    };

    if shutdown::install_signal_handlers().is_err() {
        events.gateway_not_ready("signal_handler_install_failed");
        return 1;
    }

    let authority = Arc::new(Mutex::new(GrantAuthority::new(
        config.route_ids(),
        Arc::new(MonotonicClock::new()),
        Box::new(random),
    )));
    let running = match start_control_server(
        config,
        authority,
        Arc::clone(&events),
        Arc::new(AtomicBool::new(false)),
    ) {
        Ok(running) => running,
        Err(error) => {
            events.gateway_not_ready(error.reason_code());
            return 1;
        }
    };

    match running.wait() {
        Ok(_summary) => 0,
        Err(error) => {
            events.control_connection(error.reason_code());
            1
        }
    }
}

fn parse_config_argument() -> Result<PathBuf, ()> {
    let mut arguments = env::args_os().skip(1);
    let flag = arguments.next().ok_or(())?;
    if flag.to_str() != Some("--config") {
        return Err(());
    }
    let path = arguments.next().ok_or(())?;
    if arguments.next().is_some() {
        return Err(());
    }
    Ok(PathBuf::from(path))
}
