//! Ultra-fast native Rust CLI "ba" (links only libc: no libbaku.so DT_NEEDED).
//!
//! Responsibilities:
//!   * typed flag coercion from the ba-spec registry
//!   * commands / describe / search from the local registry
//!   * daemon start/stop/status/restart/list (named sessions)
//!   * job passthrough aliases
//!   * mcp stdio handoff

mod client;
mod edit;
mod extension_cmd;
mod fluid_cmd;
mod gpu_cmd;
mod output;
mod registry_cmds;
mod session;
mod tasks_cmd;
// The render-farm pairing verbs: CLI-side plumbing only, no farm code in this binary.
#[cfg(feature = "farm")]
mod worker;

use ba_cli::args::{self, Globals, Invocation, McpArgs};
use ba_cli::{error, params};
use ba_protocol::Request;
use error::CliError;
use output as out;
use serde_json::Value;

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // A bare version probe needs only the compiled-in release string.
    if matches!(argv.as_slice(), [arg] if matches!(arg.as_str(), "-V" | "--version" | "version")) {
        return version();
    }
    dispatch(&argv)
}

fn version() -> i32 {
    out::print_text(concat!(
        "ba ",
        env!("BA_BUILD_VERSION"),
        " (",
        env!("BA_BUILD_COMMIT"),
        " ",
        env!("BA_BUILD_DATE"),
        ")\n"
    ));
    0
}

fn dispatch(argv: &[String]) -> i32 {
    let parsed = match args::parse(argv) {
        Ok(parsed) => parsed,
        Err(error) => {
            out::print_error(&error, false);
            return error.exit;
        }
    };
    let globals = parsed.globals;
    // An operation key belongs to one creation command, never to a local view or admin call.
    if globals.request_key.is_some() && !matches!(&parsed.invocation, Invocation::Run { .. }) {
        let error = CliError::validation(
            "--request-key applies to session.open and session.reset",
        )
        .with_hint(
            "Pass it with the command it identifies, e.g. ba --request-key open-1 --session shot04 session.reset.",
        );
        out::print_error(&error, globals.pretty);
        return error.exit;
    }
    match parsed.invocation {
        Invocation::Help => registry_cmds::help(&globals),
        Invocation::SubHelp(text) => {
            out::print_text(text);
            0
        }
        Invocation::Version => version(),
        Invocation::Guide => {
            out::print_text(&ba_spec::guide::guide());
            0
        }
        Invocation::Describe(list) => registry_cmds::describe(&globals, &list),
        Invocation::Commands(list) => registry_cmds::commands(&globals, &list),
        Invocation::Search(list) => registry_cmds::search(&globals, &list),
        Invocation::Daemon(list) => run_daemon(&globals, &list),
        Invocation::SessionList(list) => run_session_list(&globals, &list),
        Invocation::Extension(list) => extension_cmd::run(&globals, &list),
        Invocation::Fluid(list) => fluid_cmd::run(&globals, &list),
        #[cfg(feature = "farm")]
        Invocation::Worker(list) => worker::run(&globals, &list),
        Invocation::Mcp(args) => run_mcp(&globals, args),
        Invocation::Run { cmd, args } if cmd == "gpu" => gpu_cmd::run(&globals, &args),
        Invocation::Run { cmd, args } if cmd == "edit" => edit::run(&globals, &args),
        // The task system's words exist only while config `tasks` is on (plus the farm view of
        // `status` when config `farm` is); the config is read for them alone.
        Invocation::Run { cmd, args } if tasks_cmd::is_tasks_word(&cmd) => {
            match tasks_cmd::config() {
                Ok(config) if config.tasks => tasks_cmd::run(&globals, &cmd, &args, &config),
                #[cfg(feature = "farm")]
                Ok(config) if config.farm && cmd == "status" && args.is_empty() => {
                    tasks_cmd::run(&globals, &cmd, &args, &config)
                }
                Ok(_) => run_command(&globals, &cmd, &args),
                Err(error) => {
                    out::print_error(&error, globals.pretty);
                    error.exit
                }
            }
        }
        Invocation::Run { cmd, args } => run_command(&globals, &cmd, &args),
    }
}

fn run_command(globals: &Globals, command: &str, tokens: &[String]) -> i32 {
    if tokens
        .iter()
        .any(|token| token == "--help" || token == "-h")
    {
        return registry_cmds::describe(globals, &[command.to_string()]);
    }

    let Some(spec) = ba_spec::SpecRegistry::find_command(command) else {
        let error = registry_cmds::unknown_command(command);
        out::print_error(&error, globals.pretty);
        return error.exit;
    };

    let params = match params::coerce_params(&spec, tokens) {
        Ok(params) => params,
        Err(error) => {
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
    };

    // One keyed creation, or a command on a session still pending its reset, goes through the
    // shared logical path; every other call keeps the CLI's direct daemon flow.
    match session::logical_dispatch(globals, command, &params) {
        Ok(Some(value)) => {
            out::print_json(&value, globals.pretty);
            return if value.get("ok") == Some(&Value::Bool(false)) {
                ba_mcp::result::EXIT_CHECK_FAILED
            } else {
                0
            };
        }
        Ok(None) => {}
        Err(error) => {
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
    }

    let start = session::Start::for_command(command, globals.no_start);
    let mut resolved = match session::resolve_for_call(globals, start) {
        Ok(resolved) => resolved,
        Err(error) => {
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
    };

    // A daemon on another wire version (one too old to send keepalives, say) is not used.
    if globals.socket.is_none()
        && !matches!(command, "session.ping" | "session.shutdown")
        && let Err(error) = session::check_protocol(globals, &resolved)
    {
        out::print_error(&error, globals.pretty);
        return error.exit;
    }

    // Named sessions the CLI may start get one recovery through the supervisor.
    let can_start = globals.socket.is_none() && start.can_start();
    let mut recovered = false;
    let mut connection = match client::Client::connect(&resolved.socket_path) {
        Ok(connection) => connection,
        Err(_first_err) if can_start => {
            recovered = true;
            match recover_session(globals) {
                Ok((fresh, conn)) => {
                    resolved = fresh;
                    conn
                }
                Err(error) => {
                    out::print_error(&error, globals.pretty);
                    return error.exit;
                }
            }
        }
        Err(error) => {
            // Attach-only commands never replace a session: one that just exited is gone.
            if let Some(reason) = start.attach_reason() {
                let error = session::attach_error(&resolved.session_id, reason);
                out::print_error(&error, globals.pretty);
                return error.exit;
            }
            let error = error.with_details(serde_json::json!({
                "session": resolved.session_id,
                "socket": resolved.socket_path.display().to_string(),
                "pid": resolved.pid,
            }));
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
    };
    let ext_dir = ba_ext::env_extensions_project().map(|p| p.display().to_string());
    let request = |session: &session::Session| Request {
        id: Some("cli".to_string()),
        cmd: command.to_string(),
        params: params.clone(),
        token: session.token.clone(),
        protocol: ba_protocol::PROTOCOL_VERSION,
        extensions: ext_dir.clone(),
    };
    let mut result = connection.exchange(&request(&resolved));
    if globals.socket.is_none()
        && !globals.no_start
        && matches!(&result,Ok(response) if response.error.as_ref().is_some_and(|e|
            e.code==ba_protocol::ErrorCode::InvalidState && ba_supervisor::parking::refused(e.details.as_ref())))
    {
        drop(connection);
        let name = &resolved.session_id;
        let root = session::runtime_root(globals);
        let retried = ba_supervisor::parking::after_park(&root, name)
            .map_err(CliError::internal)
            .and_then(|_| session::call_logical(globals, name, command, &params, None));
        return match retried {
            Ok(value) => {
                out::print_json(&value, globals.pretty);
                if value["ok"] == false {
                    ba_mcp::result::EXIT_CHECK_FAILED
                } else {
                    0
                }
            }
            Err(e) => {
                out::print_error(&e, globals.pretty);
                e.exit
            }
        };
    }
    // A connection that drops before the first reply means the daemon died (e.g. it was
    // just killed and its exiting threads still held the listener). A request that was
    // never fully written can't have run, so it is retried on the recovered session; one
    // the daemon may have read is retried only for non-mutating commands, so a mutation
    // never runs twice. A daemon gone silent is treated the same: recovery replaces it.
    // A daemon shutting down refuses it unrun (SESSION_STOPPING): the recovered session is a
    // fresh daemon, started once the old one has exited.
    let retry = match &result {
        Err(client::CallError::Unsent(_)) => true,
        Err(client::CallError::NoReply(_) | client::CallError::Silent(_)) => !spec.mutating,
        Ok(response) => response.error_code() == Some(ba_protocol::ErrorCode::SessionStopping),
        Err(client::CallError::Failed(_)) => false,
    };
    // Done with this connection: recovery, or the wait for a shut-down daemon's exit, may need
    // the daemon to answer on a connection of its own.
    drop(connection);
    if retry && can_start && !recovered {
        match recover_session(globals) {
            Ok((fresh, mut connection)) => {
                resolved = fresh;
                result = connection.exchange(&request(&resolved));
            }
            Err(error) => {
                out::print_error(&error, globals.pretty);
                return error.exit;
            }
        }
    }
    match result {
        Ok(response) if response.ok => {
            let build = response.build.clone();
            let mut value = response.result.unwrap_or(Value::Null);
            if command == "session.shutdown" && globals.socket.is_none() {
                let paths = session::Paths::resolve(globals.runtime_dir.as_deref());
                paths
                    .manager()
                    .await_shutdown_exit(&mut value, &resolved.session_id);
                // The session is gone: tombstone its operation keys, so a retried open/reset
                // key cannot replay a scene from the generation that just closed.
                if let Err(error) = session::tombstone(&paths, &resolved.session_id) {
                    out::print_error(&error, globals.pretty);
                    return error.exit;
                }
            }
            let mut value = attach_recovery(value, resolved.recovery.take());
            out::attach_daemon_stale(&mut value, build.as_deref(), &resolved.session_id);
            out::print_json(&value, globals.pretty);
            // A check that ran and failed (scene.validate with errors).
            if value.get("ok") == Some(&Value::Bool(false)) {
                ba_mcp::result::EXIT_CHECK_FAILED
            } else {
                0
            }
        }
        Ok(response) => {
            out::print_response_error(&response, &resolved.session_id, globals.pretty);
            response
                .error
                .as_ref()
                .map(|error| ba_mcp::result::exit_code(error.code.as_str()))
                .unwrap_or(ba_mcp::result::EXIT_FAILURE)
        }
        Err(client::CallError::NoReply(error)) if spec.mutating => {
            let error = error
                .with_hint(
                    "The daemon dropped the connection after receiving this mutating command, so it may or may not have run; it was not retried. The next ba command restarts the session and restores the last snapshot: check the scene (scene.inspect, session.info) before repeating it.",
                )
                .with_details(serde_json::json!({
                    "session": resolved.session_id,
                    "command": command,
                    "retried": false,
                }))
                .with_retryable(false);
            out::print_error(&error, globals.pretty);
            error.exit
        }
        Err(client::CallError::Silent(error)) => {
            let error = error
                .with_hint(if spec.mutating {
                    "It may or may not have run this mutating command, so it was not retried. The next ba command replaces the daemon and restores the last snapshot: check the scene (scene.inspect, session.info) before repeating it."
                } else {
                    "Its replacement did not answer either; check \"ba daemon status\" and the daemon log."
                })
                .with_details(serde_json::json!({
                    "session": resolved.session_id,
                    "pid": resolved.pid,
                    "command": command,
                    "silent_ms": ba_protocol::silence_limit().as_millis() as u64,
                }))
                .with_retryable(false);
            out::print_error(&error, globals.pretty);
            error.exit
        }
        Err(error) => {
            let error = error.into_error();
            out::print_error(&error, globals.pretty);
            error.exit
        }
    }
}

/// Start or recover the named session through the supervisor (restoring the last
/// snapshot after a crash) and connect to it.
fn recover_session(globals: &Globals) -> Result<(session::Session, client::Client), CliError> {
    let paths = session::Paths::resolve(globals.runtime_dir.as_deref());
    let mut fresh = session::ensure_session_slow(&paths, &globals.session_name())?;
    if let Some(tok) = &globals.token {
        fresh.token = Some(tok.clone());
    }
    match client::Client::connect(&fresh.socket_path) {
        Ok(conn) => Ok((fresh, conn)),
        Err(error) => Err(error.with_details(serde_json::json!({
            "session": fresh.session_id,
            "socket": fresh.socket_path.display().to_string(),
            "pid": fresh.pid,
        }))),
    }
}

/// Mark a result produced right after a crash recovery, like SessionManager::call.
fn attach_recovery(result: Value, recovery: Option<Value>) -> Value {
    let Some(recovery) = recovery else {
        return result;
    };
    let mut map = match result {
        Value::Object(map) => map,
        other => {
            let mut map = serde_json::Map::new();
            map.insert("result".to_string(), other);
            map
        }
    };
    map.insert("_recovered".to_string(), Value::Bool(true));
    map.insert("_recovery".to_string(), recovery);
    Value::Object(map)
}

/// `ba session.list [--json]`: the logical view of this runtime root.
fn run_session_list(globals: &Globals, args: &[String]) -> i32 {
    let mut pretty = globals.pretty;
    for arg in args {
        match arg.as_str() {
            "--json" => {}
            // `--json` takes the word after it as its value, so a following --pretty lands here.
            "--pretty" | "-p" => pretty = true,
            other => {
                let error = CliError::parse(format!("unknown argument '{other}' for session.list"))
                    .with_hint("Usage: ba session.list [--pretty]");
                out::print_error(&error, globals.pretty);
                return error.exit;
            }
        }
    }
    match session::list_logical(globals) {
        Ok(value) => {
            out::print_json(&value, pretty);
            0
        }
        Err(error) => {
            out::print_error(&error, globals.pretty);
            error.exit
        }
    }
}

fn run_daemon(globals: &Globals, args: &[String]) -> i32 {
    let paths = session::Paths::resolve(globals.runtime_dir.as_deref());
    let mut operation: Option<String> = None;
    let mut name: Option<String> = None;
    let mut all = false;
    let mut kill = false;
    for arg in args {
        if arg == "--json" {
            continue;
        }
        if arg == "--all" {
            all = true;
            continue;
        }
        if arg == "--kill" {
            kill = true;
            continue;
        }
        if arg.starts_with('-') {
            let error = CliError::parse(format!("unknown flag '{arg}' for daemon")).with_hint(
                "Usage: ba daemon <start|stop|status|restart|list> [NAME] [--session NAME] [--all] [--kill]",
            );
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
        if operation.is_none() {
            operation = Some(arg.clone());
        } else if name.is_none() {
            name = Some(arg.clone());
        } else {
            let error = CliError::parse(format!("unexpected argument '{arg}' for daemon"));
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
    }
    let Some(operation) = operation else {
        let error = CliError::parse("ba daemon needs one of start, stop, status, restart, list")
            .with_hint("Example: ba daemon start --session hero");
        out::print_error(&error, globals.pretty);
        return error.exit;
    };

    if let (Some(pos), Some(flag)) = (&name, &globals.session)
        && pos != flag
    {
        let error = CliError::parse(format!(
            "conflicting session names: positional '{pos}' vs --session '{flag}'"
        ))
        .with_hint("Specify the session name once (either positional or via --session).");
        out::print_error(&error, globals.pretty);
        return error.exit;
    }

    if all {
        if operation != "stop" {
            let error = CliError::parse(format!(
                "--all is only supported for 'ba daemon stop', not '{operation}'"
            ));
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
        if name.is_some() || globals.session.is_some() {
            let error = CliError::parse("cannot combine --all with a specific session name")
                .with_hint("Use 'ba daemon stop --all' to stop every running session.");
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
    }

    if kill && operation != "stop" {
        let error = CliError::parse(format!(
            "--kill is only supported for 'ba daemon stop', not '{operation}'"
        ));
        out::print_error(&error, globals.pretty);
        return error.exit;
    }

    let explicit_session = name.is_some() || globals.has_explicit_session();
    let name = name.unwrap_or_else(|| globals.session_name());
    let how = session::StopWait { kill };

    // A restart stops before it starts, so refusing a generated handle afterwards would already
    // have destroyed it. Refuse before stopping: generated ids are attach-only.
    if operation == "restart" {
        match session::generated_name(&paths, &name) {
            Ok(true) => {
                let error = session::generated_error(&name);
                out::print_error(&error, globals.pretty);
                return error.exit;
            }
            Ok(false) => {}
            Err(error) => {
                out::print_error(&error, globals.pretty);
                return error.exit;
            }
        }
    }

    let result: Result<Value, CliError> = match operation.as_str() {
        "list" => Ok(session::list_sessions(&paths)),
        "start" => session::ensure_session(&paths, &name, session::Start::Auto)
            .and_then(|_| session::session_status(&paths, &name)),
        "status" => session::session_status(&paths, &name),
        "stop" if all => session::stop_all_sessions(&paths, how),
        "stop" if !explicit_session => session::stop_default_or_hint(&paths, how),
        "stop" => session::stop_session(&paths, &name, how),
        "restart" => session::stop_session(&paths, &name, session::StopWait { kill: true })
            .and_then(|_| {
                session::ensure_session(&paths, &name, session::Start::Auto)
                    .and_then(|_| session::session_status(&paths, &name))
            }),
        other => Err(
            CliError::parse(format!("unknown daemon operation '{other}'"))
                .with_hint("Use start, stop, status, restart or list."),
        ),
    };
    match result {
        Ok(value) => {
            out::print_json(&value, globals.pretty);
            0
        }
        Err(error) => {
            out::print_error(&error, globals.pretty);
            error.exit
        }
    }
}

fn run_mcp(globals: &Globals, args: McpArgs) -> i32 {
    let session = globals.session_name();
    // One canonical binding for the process, resolved before the editor is reachable, so a
    // typo fails at startup instead of on the first edit call. The project path is passed
    // in memory, never through the environment.
    let edit = match args.edit.as_deref().map(canonical_project) {
        None => None,
        Some(Ok(project)) => Some(project),
        Some(Err(error)) => {
            out::print_error(&error, globals.pretty);
            return error.exit;
        }
    };
    // SAFETY: the CLI is single-threaded here and has not spawned any threads;
    // these variables are the documented handoff to ba-mcp (RS-17).
    unsafe {
        std::env::set_var("BAKU_SESSION", &session);
        if let Some(runtime_dir) = &globals.runtime_dir {
            std::env::set_var("BAKU_RUNTIME_DIR", runtime_dir);
        }
    }
    ba_mcp::run_mcp_stdio_with_options(ba_mcp::StdioOptions {
        session_id: session,
        output_schema: !args.no_output_schema,
        edit,
        extensions: args.extensions.or_else(ba_ext::env_extensions_project),
    })
}

/// The canonical existing directory `--edit` names: symlinks resolved, so the binding is
/// stable for every later call of this process.
fn canonical_project(path: &std::path::Path) -> Result<std::path::PathBuf, CliError> {
    let canonical = std::fs::canonicalize(path).map_err(|error| {
        CliError::validation(format!(
            "--edit {} is not an existing project directory: {error}",
            path.display()
        ))
        .with_hint("Pass the project directory or project.json.")
    })?;
    if canonical.file_name().is_some_and(|n| n == "project.json") && canonical.is_file() {
        return Ok(canonical.parent().unwrap().to_owned());
    }
    if !canonical.is_dir() {
        return Err(CliError::validation(format!(
            "--edit {} is not a directory",
            canonical.display()
        ))
        .with_hint("Pass the project directory or project.json."));
    }
    Ok(canonical)
}
