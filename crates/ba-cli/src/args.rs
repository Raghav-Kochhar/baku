//! Global flag parsing and command dispatch table.
//!
//! Global flags (`--session`, `--socket`, `--token`, `--runtime-dir`,
//! `--pretty`/`-p`, `--no-start`, `--request-key`) may appear **anywhere** on the
//! command line before `--`, for example:
//!   * `ba --session hero session.ping`
//!   * `ba session.ping --session hero`
//!   * `ba daemon stop --session hero`
//!   * `ba --session hero daemon stop`
//!
//! Precedence & conflict rules:
//!   * Tokens after `--` are passed verbatim to the command and are never
//!     interpreted as global flags.
//!   * Values immediately following `--json`, `--params`, `--file`, or `-f`
//!     are consumed verbatim as that flag's value.
//!   * Repeating a single-valued global flag with conflicting values (e.g.
//!     `--session a daemon stop --session b`) fails with `PARSE_ERROR`.
//!   * None of the 83 registered commands declare a top-level parameter named
//!     after a global flag; if a command ever needs a literal parameter with a
//!     matching name, pass it via `--json '{...}'` or after `--`.
//!   * `--params` is an alias of `--json` except on commands that declare a
//!     parameter named `params` (script.run, custom properties),
//!     where it is that parameter's typed flag; see `params.rs`.

use crate::error::CliError;
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Globals {
    pub session: Option<String>,
    pub socket: Option<PathBuf>,
    pub token: Option<String>,
    pub runtime_dir: Option<PathBuf>,
    /// One stable key for a retried session.open/session.reset (`--request-key`).
    pub request_key: Option<String>,
    pub pretty: bool,
    pub no_start: bool,
}

impl Globals {
    /// Precedence: --session, then $BAKU_SESSION, then "default".
    pub fn session_name(&self) -> String {
        self.session
            .clone()
            .or_else(|| std::env::var("BAKU_SESSION").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "default".to_string())
    }

    /// True when the caller explicitly selected a session via `--session` or
    /// `$BAKU_SESSION`.
    pub fn has_explicit_session(&self) -> bool {
        self.session.is_some()
            || std::env::var("BAKU_SESSION")
                .ok()
                .is_some_and(|s| !s.is_empty())
    }

    #[allow(dead_code)]
    pub fn token_from_env(&self) -> Option<String> {
        std::env::var("BAKU_TOKEN").ok().filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone)]
pub enum Invocation {
    Help,
    /// "ba <subcommand> --help": that subcommand's usage.
    SubHelp(&'static str),
    Version,
    Guide,
    /// "ba describe" / "ba help" (no argument means help).
    Describe(Vec<String>),
    Commands(Vec<String>),
    Search(Vec<String>),
    Daemon(Vec<String>),
    /// "ba session.list": the logical view (live and pending) of this runtime root.
    SessionList(Vec<String>),
    /// "ba extension <install|list|describe|verify|remove>": generic extension host CLI.
    Extension(Vec<String>),
    /// "ba fluid <presets|solve|bench>": the standalone pure-Rust + WGSL GPU fluid CLI,
    /// answered locally so it never needs a Blender daemon or `libbaku.so`.
    Fluid(Vec<String>),
    /// "ba worker join|host|revoke": the render-farm pairing verbs (feature `farm`),
    /// answered before registry dispatch because they are not `ba-spec` commands.
    #[cfg(feature = "farm")]
    Worker(Vec<String>),
    Mcp(McpArgs),
    Run {
        cmd: String,
        args: Vec<String>,
    },
}

/// "ba mcp" flags (it serves stdio).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpArgs {
    /// Leave each tool's outputSchema out of tools/list.
    pub no_output_schema: bool,
    /// Bind one local `edit` tool to this existing project directory.
    pub edit: Option<PathBuf>,
    /// Optional project directory for local read-only extension search and verified import.
    pub extensions: Option<PathBuf>,
}

const MCP_USAGE: &str = "Usage: ba mcp [--session NAME] [--runtime-dir PATH] [--edit DIR] [--extensions DIR] [--no-output-schema]";

/// Usage of `ba worker` (feature `farm`): pairing verbs answered before registry dispatch.
/// The ticket itself is never a command-line value, so none of these forms takes one.
#[cfg(feature = "farm")]
pub const WORKER_USAGE: &str = "Usage:
  ba worker join                     print this worker's public id, then read one ticket (hidden tty)
  ba worker join -                   the same, reading one bounded ticket line from stdin
  ba [--session NAME] worker host <worker-id>
                                     authorize NAME (default: the selected session) on a worker;
                                     print its ticket, or nothing when the worker is already trusted
  ba worker revoke <id>              remove every grant to that worker (or its home, on a worker)

A worker or home id is 64 hex characters; an invite id is 32. A ticket goes only through a
terminal or a private pipe: never argv, the environment or a log. The ba-daemon installed beside
this ba performs the operation, in this runtime folder (--runtime-dir, BAKU_RUNTIME_DIR, ~/.baku).
";

fn parse_mcp_args(rest: &[String]) -> Result<McpArgs, CliError> {
    let mut args = McpArgs::default();
    let mut i = 0;
    while let Some(arg) = rest.get(i) {
        match arg.as_str() {
            "--no-output-schema" => {
                args.no_output_schema = true;
                i += 1;
            }
            "--edit" => {
                let value = rest.get(i + 1).ok_or_else(|| {
                    CliError::parse("--edit needs a project directory").with_hint(MCP_USAGE)
                })?;
                set_edit(&mut args, value)?;
                i += 2;
            }
            "--extensions" => {
                let val = rest.get(i + 1).ok_or_else(|| {
                    CliError::parse("--extensions expects a directory path").with_hint(MCP_USAGE)
                })?;
                args.extensions = Some(absolute(val));
                i += 2;
            }
            other => {
                if let Some(val) = other.strip_prefix("--extensions=") {
                    if val.is_empty() {
                        return Err(CliError::parse("--extensions expects a directory path")
                            .with_hint(MCP_USAGE));
                    }
                    args.extensions = Some(absolute(val));
                } else if let Some(value) = other.strip_prefix("--edit=") {
                    set_edit(&mut args, value)?;
                } else {
                    return Err(
                        CliError::parse(format!("unexpected argument '{arg}' for mcp"))
                            .with_hint(MCP_USAGE),
                    );
                }
                i += 1;
            }
        }
    }
    Ok(args)
}

/// One `--edit` binding: `~` expanded and made absolute (existence is checked where the
/// process binds it), and never a flag's own spelling in the value's place.
fn set_edit(args: &mut McpArgs, value: &str) -> Result<(), CliError> {
    let value = value.trim();
    if value.is_empty() || value.starts_with('-') {
        return Err(
            CliError::parse("--edit needs a project directory, not a flag").with_hint(MCP_USAGE),
        );
    }
    let path = absolute(value);
    if let Some(previous) = &args.edit
        && previous != &path
    {
        return Err(CliError::parse(format!(
            "conflicting --edit values: '{}' vs '{value}'",
            previous.display()
        ))
        .with_hint("Bind one project directory: pass --edit once."));
    }
    args.edit = Some(path);
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Parsed {
    pub globals: Globals,
    pub invocation: Invocation,
}

const VALUE_GLOBALS: &[&str] = &["session", "socket", "token", "runtime-dir", "request-key"];
const BOOL_GLOBALS: &[&str] = &["pretty", "no-start"];

fn is_global_name(name: &str) -> bool {
    VALUE_GLOBALS.contains(&name) || BOOL_GLOBALS.contains(&name)
}

pub fn parse(argv: &[String]) -> Result<Parsed, CliError> {
    let mut globals = Globals::default();
    let mut command: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;

    while i < argv.len() {
        let arg = &argv[i];

        // Everything after "--" goes verbatim to the command.
        if arg == "--" {
            if command.is_some() {
                rest.push("--".to_string());
                rest.extend(argv[i + 1..].iter().cloned());
            } else if let Some(cmd) = argv.get(i + 1) {
                command = Some(cmd.clone());
                rest.extend(argv[i + 2..].iter().cloned());
            }
            break;
        }

        // Before the command, -h/--help and -V/--version short-circuit.
        if command.is_none() && (arg == "-h" || arg == "--help") {
            return Ok(Parsed {
                globals,
                invocation: Invocation::Help,
            });
        }
        if command.is_none() && (arg == "-V" || arg == "--version") {
            return Ok(Parsed {
                globals,
                invocation: Invocation::Version,
            });
        }

        // Handle --name=value global flags anywhere before "--".
        if let Some((name, value)) = split_global(arg) {
            if is_global_name(name) {
                apply_global(&mut globals, name, Some(value))?;
                i += 1;
                continue;
            }
            if command.is_none() {
                return Err(misplaced_flag(arg, &argv[i + 1..]));
            }
            rest.push(arg.clone());
            i += 1;
            continue;
        }

        // Handle standalone global flags anywhere before "--".
        match arg.as_str() {
            "--pretty" | "-p" => {
                globals.pretty = true;
                i += 1;
                continue;
            }
            "--no-start" => {
                globals.no_start = true;
                i += 1;
                continue;
            }
            "--session" | "--socket" | "--token" | "--runtime-dir" | "--request-key" => {
                let value = argv.get(i + 1).ok_or_else(|| {
                    CliError::parse(format!("{arg} expects a value"))
                        .with_hint("Example: ba --session hero session.ping")
                })?;
                apply_global(&mut globals, &arg[2..], Some(value.clone()))?;
                i += 2;
                continue;
            }
            _ => {}
        }

        if command.is_none() {
            if arg.starts_with('-') && arg != "-" {
                return Err(misplaced_flag(arg, &argv[i + 1..]));
            }
            command = Some(arg.clone());
            i += 1;
            continue;
        }

        // Keep payload-bearing command flags paired with their value so a raw
        // JSON payload or path is never scanned as a global flag.
        if matches!(arg.as_str(), "--json" | "--params" | "--file" | "-f") {
            rest.push(arg.clone());
            if let Some(next) = argv.get(i + 1) {
                rest.push(next.clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        rest.push(arg.clone());
        i += 1;
    }

    let Some(command) = command else {
        return Ok(Parsed {
            globals,
            invocation: Invocation::Help,
        });
    };

    let wants_help = rest
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "-h" || arg == "--help");
    if wants_help && let Some(text) = subcommand_help(&command, rest.first()) {
        return Ok(Parsed {
            globals,
            invocation: Invocation::SubHelp(text),
        });
    }

    let invocation = match command.as_str() {
        "commands" => Invocation::Commands(rest),
        "describe" => Invocation::Describe(rest),
        "help" => {
            if !rest.is_empty() {
                eprintln!(
                    "[ba] warning: ba help <command> is deprecated; use ba describe <command> instead"
                );
            }
            Invocation::Describe(rest)
        }
        "guide" => Invocation::Guide,
        "search" => Invocation::Search(rest),
        "daemon" => Invocation::Daemon(rest),
        "session.list" => Invocation::SessionList(rest),
        "extension" => Invocation::Extension(rest),
        "fluid" => Invocation::Fluid(rest),
        #[cfg(feature = "farm")]
        "worker" => Invocation::Worker(rest),
        "script" => script_invocation(rest)?,
        "mcp" => Invocation::Mcp(parse_mcp_args(&rest)?),
        "version" => Invocation::Version,
        "job" => {
            let (sub, tail) = rest.split_first().ok_or_else(|| {
                CliError::parse(format!("'ba {command}' needs a subcommand"))
                    .with_hint(format!("Example: ba {command} list."))
            })?;
            eprintln!(
                "[ba] warning: ba {command} {sub} is deprecated; use ba {command}.{sub} instead"
            );
            Invocation::Run {
                cmd: format!("{command}.{sub}"),
                args: tail.to_vec(),
            }
        }
        other => Invocation::Run {
            cmd: other.to_string(),
            args: rest,
        },
    };
    Ok(Parsed {
        globals,
        invocation,
    })
}

/// The error for `flag`, not a global flag, given before the command name; `after` is the rest of
/// the command line. A parameter of the command that follows is named as such, with the one place
/// it goes: after the command name.
fn misplaced_flag(flag: &str, after: &[String]) -> CliError {
    let name = flag.trim_start_matches('-');
    let name = name.split_once('=').map_or(name, |(name, _)| name);
    // The command: the first word that names one (flag values, the misplaced one's included,
    // are skipped).
    let command_of = |word: &str| match word {
        "script" => Some("script.run".to_string()),
        other => ba_spec::SpecRegistry::find_command(other).map(|_| other.to_string()),
    };
    let found = after
        .iter()
        .take_while(|word| *word != "--")
        .find_map(|word| command_of(word).map(|cmd| (word.as_str(), cmd)));
    let unknown = CliError::parse(format!("unknown global flag '{flag}'")).with_hint(
        "See ba --help for the global flags; a command's parameters go after the command name.",
    );
    let Some((word, cmd)) = found else {
        return unknown;
    };
    let is_param = ba_spec::SpecRegistry::find_command(&cmd)
        .is_some_and(|spec| spec.params_schema["properties"].get(name).is_some());
    if !is_param {
        return unknown;
    }
    CliError::parse(format!(
        "'--{name}' is a parameter of {cmd}, not a global flag: it goes after the command name"
    ))
    .with_hint(format!(
        "ba [global flags] {word} --{name} <value> ...: a command's parameters follow it; global flags (--session, --pretty, ...) may go anywhere."
    ))
    .with_details(serde_json::json!({"flag": format!("--{name}"), "command": cmd}))
}

/// Usage of the CLI's own subcommands for --help. Registry commands (including
/// "ba job list --help") print their describe text instead, so they return None.
pub fn subcommand_help(command: &str, first: Option<&String>) -> Option<&'static str> {
    let bare = first.is_none_or(|arg| arg.starts_with('-'));
    Some(match command {
        "extension" => concat!(
            "Usage: ba extension <install|list|describe|verify|remove> [OPTIONS]\n\n",
            "Manage verified, BLAKE3-locked Baku extensions for a project:\n",
            "  install <dir|archive> [--project DIR] [--grant e1,e2]  verify & lock a package\n",
            "  list --query <q> [--limit 1..3] [--project DIR]        1-turn ranked search (max 3)\n",
            "  describe <id|ext:sel> [--operation OP] [--full]        inspect one operation schema\n",
            "  verify [--project DIR]                                 re-verify lock, blobs & index\n",
            "  remove <id> [--project DIR]                            remove from lock & re-index\n"
        ),
        "gpu" => {
            "Usage: ba gpu status | ba [--session NAME] gpu run -- PROGRAM [ARG...]\nRun an external GPU workload in the host queue. Baku renders and fluid solves already queue.\n"
        }
        "fluid" => concat!(
            "Usage: ba fluid <presets|solve|bench> [OPTIONS]\n\n",
            "Run the standalone pure-Rust + WGSL GPU fluid solver: no Blender daemon, no Python.\n",
            "  presets                                     list scenarios, liquid/gas/adhesion presets (no GPU)\n",
            "  solve [--scene SCENARIO] [--preset NAME] [--res N|x,y,z] [--frames F]\n",
            "        [--particles P] [--out-dir DIR] [--format bfluid|ply|obj|vdb] [--no-mesh]\n",
            "        [--layers liquid,thin_film,shallow_water,vdb] [--thin-film] [--shallow-water]\n",
            "        [--frame-start N] [--preroll N] [--stride N]\n",
            "                                              simulate a scenario, print a JSON summary\n",
            "  bench [--scene blood|fireball] [--res N] [--frames F] [--particles P] [--no-mesh]\n",
            "                                              run the canonical GPU benchmark (JSON BenchReport)\n\n",
            "High-level scenarios (pick one first — automatically couples the right 3D + 2D solvers):\n",
            "  wall_splat_rivulets  1 blood impact + sticky wall + 2D GPU thin-film rivulets (zero popcorn)\n",
            "  lake_splash          1 water plunge + 2D GPU shallow-water waves/wakes\n",
            "  swamp_plunge         1 viscous murky plunge + 2D GPU shallow-water damped wake\n",
            "  blood_spray          1 directional arterial spray + whitewater mist + Spatial PCA sheets\n",
            "  fireball             sparse 8^3-brick combustion fireball + smoke -> OpenVDB (.vdb)\n",
            "  smoke_plume          rising turbulent smoke plume -> OpenVDB (.vdb)\n\n",
            "Animated layers: ba fluid solve --scene wall_splat_rivulets --frames 24 --out-dir /tmp/splat\n",
            "  Writes sequence.json + all enabled layers; --layers selects a comma-separated subset.\n",
            "  liquid: frame_0001.bfluid (gradient normals, velocity, whitewater); vdb: frame_0001.vdb.\n",
            "  thin_film_0001.ba_mseq: closed wall mesh with thickness (m) + wet_mask;\n",
            "  shallow_water_0001.ba_mseq: displaced wave grid with height (m) + foam crest mask.\n",
            "  --format obj|ply adds per-layer mesh files. --thin-film / --shallow-water attach a grid.\n",
            "  --preroll warms up before frame 1 (or --frame-start); --stride holds samples without skipping physics.\n",
            "  In Blender: ba.fluid.import_sequence({sequence_dir:'/tmp/splat'}) then ba.render.sequence(...).\n",
            "  Seek: ba.fluid.load_sequence_frame({object:'Wet',sequence_dir:'/tmp/splat',layer:'thin_film',frame:8}).\n\n",
            "Authoring rules (enforced fail-closed with fix_hint):\n",
            "  1) Use ONE clean connected emitter (or a scenario preset) — NEVER stack overlapping spheres.\n",
            "  2) Every emitter must start strictly OUTSIDE solid colliders (never inside a wall).\n",
            "Defaults: solve blood, 24 frames, 128^3, 200000 particles; bench blood, 100 frames.\n",
            "Only solve and bench initialize the GPU (on frame 0); presets and help never touch the GPU.\n"
        ),
        "mcp" => concat!(
            "Usage: ba mcp [--session NAME] [--edit DIR] [--extensions DIR] [--no-output-schema]\n\n",
            "Serve the command registry as MCP tools over stdio (scene.inspect -> scene_inspect,\n",
            "plus ba_describe). Stateless MCP: session_open/session_reset without a session\n",
            "returns a new id. Pass session on subsequent calls; session_list lists ids.\n",
            "Legacy MCP: --session selects the initial session, ba_session_use switches it.\n",
            "The session's daemon starts on first use, with the GPU when the machine has one\n",
            "(BAKU_GPU=1/0 forces it). Keep the outputSchemas for code mode;\n",
            "--no-output-schema omits result schemas from tools/list.\n",
            "--edit DIR adds one local, session-less edit tool bound to the canonical existing\n",
            "project directory (the catalog is unchanged without it); ba_describe edit shows\n",
            "its project, transaction, history, build and review actions.\n"
        ),
        "daemon" => concat!(
            "Usage: ba daemon <start|stop|status|restart|list> [NAME] [--session NAME] [--all]\n\n",
            "Manage session daemons: start, stop, restart or report one session (NAME or\n",
            "--session, default \"default\"), list every session, or stop them all with --all.\n"
        ),
        "session.list" => concat!(
            "Usage: ba session.list [--pretty]\n\n",
            "List the running, starting, pending and parked session ids of this runtime root as JSON\n",
            "(always; --json is accepted for symmetry), without starting Blender or pinging a\n",
            "session. 'ba daemon list' stays the physical view: pids, sockets and stale records.\n"
        ),
        #[cfg(feature = "farm")]
        "worker" => WORKER_USAGE,
        "script" => concat!(
            "Usage: ba script <FILE | - | --text NAME> [--params OBJ] [--module_paths DIRS] [--root DIR]\n",
            "                 [--post JSON] [--timeout_ms N]\n\n",
            "Run one JavaScript program with script.run in the session's daemon and print its\n",
            "result: the FILE, stdin (\"-\"), or --text NAME, a Text datablock the open .blend\n",
            "carries. Exactly one source. A program a .blend carries (--text) is compiled as\n",
            "Psychoscript JavaScript and runs in the closed in-memory scene-editing profile, so\n",
            "Python syntax does not compile and config, session, asset, render, snapshot and\n",
            "filesystem commands are refused. ba describe script.run --full shows the program's\n",
            "globals. FILE's relative imports resolve next to it and errors name it.\n",
            "--module_paths takes a path list separated by the platform's path separator (or a\n",
            "JSON array); relative paths are made absolute. --post '{\"preview\": {\"path\": \"/tmp/p.png\"}}'\n",
            "renders one preview after a successful caller program.\n"
        ),
        "guide" => {
            "Usage: ba guide\n\nPrint the guide: what to use when, the workflow, errors, jobs and sessions.\n"
        }
        "commands" => {
            "Usage: ba commands [--full] [--json] [--category NAME]\n\nList each category with its commands; --full adds every summary (or every spec with --json).\n"
        }
        "describe" | "help" => {
            "Usage: ba describe <command> [--full] [--json]\n       ba describe --errors [--json]\n\nPrint a command's signature (parameters with types, units and defaults, result keys)\nand one example; --full adds the full description, parameter texts, result schema and\nevery example. --errors lists every error code with its meaning, fix and retryability.\n"
        }
        "search" => {
            "Usage: ba search <term> [--json]\n\nFind commands whose name, summary or description matches.\n"
        }
        "job" if bare => concat!(
            "Usage: ba job <list|status|wait|cancel> [--param value ...]\n\n",
            "Deprecated shorthand (use ba job.<sub>) for job.list, job.status, job.wait and job.cancel; ba describe job.wait\n",
            "shows a subcommand's parameters.\n"
        ),
        _ => return None,
    })
}

/// "ba script FILE|-": script.run with the program read from FILE or stdin; other flags
/// pass through (--params, --timeout_ms, ...). Without a positional it is plain script.run.
fn script_invocation(rest: Vec<String>) -> Result<Invocation, CliError> {
    let mut args = Vec::with_capacity(rest.len() + 1);
    let mut source = None;
    let mut tokens = rest.into_iter().peekable();
    while let Some(token) = tokens.next() {
        if source.is_none() && (token == "-" || !token.starts_with('-')) {
            source = Some(token);
        } else if let Some(key) = path_flag(&token) {
            // Directories for the daemon, which has its own working directory.
            let value = match token.split_once('=') {
                Some((_, value)) => Some(value.to_string()),
                None => tokens.next(),
            };
            let Some(value) = value else {
                return Err(CliError::validation(format!("--{key} needs a value")));
            };
            args.push(format!("--{key}={}", path_value(key, &value)?));
        } else {
            // A flag takes the next token as its value, unless that is the program
            // (a bare boolean flag before the file or -).
            let program_next = |next: &String| {
                source.is_none() && (next == "-" || std::path::Path::new(next).is_file())
            };
            let pairs = token.starts_with("--") && !token.contains('=');
            args.push(token);
            if pairs && let Some(value) = tokens.next_if(|next| !program_next(next)) {
                args.push(value);
            }
        }
    }
    if let Some(source) = source {
        // A file is the daemon's to read (script.run path), so one place reads it; stdin has
        // no file, so its program goes as code.
        if source == "-" {
            let mut code = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut code).map_err(|error| {
                CliError::validation(format!("failed to read the script from stdin: {error}"))
            })?;
            args.insert(0, format!("--code={code}"));
        } else {
            let path = absolute(&source);
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            args.insert(0, format!("--path={}", path.display()));
        }
    }
    Ok(Invocation::Run {
        cmd: "script.run".to_string(),
        args,
    })
}

/// script.run's directory flags: --module_paths and --root.
fn path_flag(token: &str) -> Option<&'static str> {
    match token.split_once('=').map_or(token, |(name, _)| name) {
        "--module_paths" => Some("module_paths"),
        "--root" => Some("root"),
        _ => None,
    }
}

/// --root DIR, or --module_paths as a path list (the platform separator) or a JSON array,
/// with relative paths made absolute.
fn path_value(key: &str, value: &str) -> Result<String, CliError> {
    if key == "root" {
        return Ok(absolute(value).display().to_string());
    }
    let list: Vec<String> = if value.trim_start().starts_with('[') {
        serde_json::from_str(value).map_err(|error| {
            let example = if cfg!(windows) { "a;b" } else { "a:b" };
            CliError::validation(format!("--module_paths: {error}")).with_hint(format!(
                "Pass a path list ({example}) or a JSON array of strings."
            ))
        })?
    } else {
        std::env::split_paths(value)
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    };
    let list: Vec<String> = list
        .iter()
        .map(|path| absolute(path).display().to_string())
        .collect();
    Ok(serde_json::to_string(&list).unwrap_or_default())
}

/// `path` with `~` expanded and made absolute, without requiring it to exist. On Windows this
/// resolves drive-relative names (`C:foo`), forward slashes and UNC paths as Windows does.
fn absolute(path: &str) -> std::path::PathBuf {
    let path = ba_protocol::platform::expand_home(path);
    if path.is_absolute() {
        path
    } else {
        std::path::absolute(&path).unwrap_or(path)
    }
}

fn split_global(arg: &str) -> Option<(&str, String)> {
    let body = arg.strip_prefix("--")?;
    let (name, value) = body.split_once('=')?;
    if name.is_empty() {
        return None;
    }
    Some((name, value.to_string()))
}

fn check_conflict(flag: &str, existing: Option<&str>, incoming: &str) -> Result<(), CliError> {
    if let Some(prev) = existing
        && prev != incoming
    {
        return Err(CliError::parse(format!(
            "conflicting --{flag} values: '{prev}' vs '{incoming}'"
        ))
        .with_hint(format!("Pass --{flag} only once.")));
    }
    Ok(())
}

fn apply_global(globals: &mut Globals, name: &str, value: Option<String>) -> Result<(), CliError> {
    let value = value.unwrap_or_default();
    match name {
        "session" => {
            let clean = non_empty(name, value)?;
            check_conflict("session", globals.session.as_deref(), &clean)?;
            globals.session = Some(clean);
        }
        "socket" => {
            let clean = non_empty(name, value)?;
            let existing = globals
                .socket
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            check_conflict("socket", existing.as_deref(), &clean)?;
            // cmd.exe does not expand ~; the CLI does so every platform reads it alike.
            globals.socket = Some(ba_protocol::platform::expand_home(&clean));
        }
        "token" => {
            check_conflict("token", globals.token.as_deref(), &value)?;
            globals.token = Some(value);
        }
        "request-key" => {
            let clean = non_empty(name, value)?;
            check_conflict("request-key", globals.request_key.as_deref(), &clean)?;
            validate_request_key(&clean)?;
            globals.request_key = Some(clean);
        }
        "runtime-dir" => {
            let clean = non_empty(name, value)?;
            let existing = globals
                .runtime_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            check_conflict("runtime-dir", existing.as_deref(), &clean)?;
            globals.runtime_dir = Some(ba_protocol::platform::expand_home(&clean));
        }
        "pretty" => {
            globals.pretty = parse_bool(&value).ok_or_else(|| {
                CliError::parse(format!("--pretty expects true/false, got '{value}'")).with_hint(
                    "Use a bare --pretty, or --pretty=true|false (also 1/0, yes/no, on/off).",
                )
            })?;
        }
        "no-start" => {
            globals.no_start = parse_bool(&value).ok_or_else(|| {
                CliError::parse(format!("--no-start expects true/false, got '{value}'")).with_hint(
                    "Use a bare --no-start, or --no-start=true|false (also 1/0, yes/no, on/off).",
                )
            })?;
        }
        other => {
            return Err(CliError::parse(format!("unknown global flag '--{other}'"))
                .with_hint("See ba --help for global flags."));
        }
    }
    Ok(())
}

fn non_empty(flag: &str, value: String) -> Result<String, CliError> {
    if value.is_empty() {
        let example = match flag {
            "session" => "--session hero",
            "socket" => "--socket /path/to/daemon.sock",
            "request-key" => "--request-key open-shot04-1",
            _ => "--runtime-dir /path/to/runtime",
        };
        Err(
            CliError::parse(format!("--{flag} must not be empty")).with_hint(format!(
                "Pass a value, e.g. {example}, or leave --{flag} out."
            )),
        )
    } else {
        Ok(value)
    }
}

/// Operation keys are 1..MAX_KEY_BYTES printable ASCII characters, the receipt store's rule,
/// so a bad one fails before any receipt or daemon work.
fn validate_request_key(key: &str) -> Result<(), CliError> {
    let max = ba_supervisor::receipt::MAX_KEY_BYTES;
    if key.len() <= max && key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Ok(());
    }
    Err(CliError::validation(format!(
        "--request-key must be 1-{max} printable ASCII characters"
    ))
    .with_hint(
        "Use one stable key per logical open/reset attempt, e.g. --request-key open-shot04-1.",
    ))
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn parsed_for(argv: &[&str]) -> Parsed {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        parse(&argv).expect("parse")
    }

    fn err_for(argv: &[&str]) -> CliError {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        parse(&argv).expect_err("expected parse error")
    }

    #[test]
    fn parses_globals_before_command() {
        let parsed = parsed_for(&[
            "--session",
            "hero",
            "--socket",
            "/tmp/x.sock",
            "--pretty",
            "session.ping",
        ]);
        assert_eq!(parsed.globals.session.as_deref(), Some("hero"));
        assert_eq!(
            parsed.globals.socket.as_deref(),
            Some(std::path::Path::new("/tmp/x.sock"))
        );
        assert!(parsed.globals.pretty);
        match parsed.invocation {
            Invocation::Run { cmd, args } => {
                assert_eq!(cmd, "session.ping");
                assert!(args.is_empty());
            }
            other => panic!("unexpected invocation: {other:?}"),
        }
    }

    #[test]
    fn parses_globals_after_subcommands_and_commands() {
        // daemon stop --session v
        let p = parsed_for(&["daemon", "stop", "--session", "v", "--pretty"]);
        assert_eq!(p.globals.session.as_deref(), Some("v"));
        assert!(p.globals.pretty);
        match p.invocation {
            Invocation::Daemon(args) => assert_eq!(args, vec!["stop"]),
            other => panic!("unexpected: {other:?}"),
        }

        // daemon --session v stop
        let p2 = parsed_for(&["daemon", "--session", "v", "stop"]);
        assert_eq!(p2.globals.session.as_deref(), Some("v"));
        match p2.invocation {
            Invocation::Daemon(args) => assert_eq!(args, vec!["stop"]),
            other => panic!("unexpected: {other:?}"),
        }

        // normal command with globals interspersed after command flags
        let p3 = parsed_for(&[
            "object.create",
            "--type",
            "cube",
            "--session",
            "demo",
            "--no-start",
        ]);
        assert_eq!(p3.globals.session.as_deref(), Some("demo"));
        assert!(p3.globals.no_start);
        match p3.invocation {
            Invocation::Run { cmd, args } => {
                assert_eq!(cmd, "object.create");
                assert_eq!(args, vec!["--type", "cube"]);
            }
            other => panic!("unexpected: {other:?}"),
        }

        // job / mcp with trailing globals
        let pj = parsed_for(&["job", "list", "--session", "s1"]);
        assert_eq!(pj.globals.session.as_deref(), Some("s1"));
        assert!(matches!(pj.invocation, Invocation::Run { ref cmd, .. } if cmd == "job.list"));

        let pm = parsed_for(&["mcp", "--session", "m1", "--runtime-dir", "/tmp/rt"]);
        assert_eq!(pm.globals.session.as_deref(), Some("m1"));
        assert!(matches!(pm.invocation, Invocation::Mcp(ref a) if a == &McpArgs::default()));

        let flag = parse_mcp_args(&["--no-output-schema".to_string()]).unwrap();
        assert!(flag.no_output_schema);
        assert!(parse_mcp_args(&["--no-output-schema=1".to_string()]).is_err());
        assert!(parse_mcp_args(&["--listen".to_string()]).is_err());
        assert!(parse_mcp_args(&["--bogus".to_string()]).is_err());

        // --edit binds one existing project directory; without it the default is unchanged.
        assert_eq!(parse_mcp_args(&[]).unwrap(), McpArgs::default());
        assert_eq_edit(&parse_mcp_args(&["--edit".to_string(), "/p".to_string()]));
        assert_eq_edit(&parse_mcp_args(&["--edit=/p".to_string()]));
        assert!(
            parse_mcp_args(&[
                "--edit".to_string(),
                "/p".to_string(),
                "--edit".to_string(),
                "/p".to_string()
            ])
            .is_ok(),
            "an identical duplicate is allowed"
        );
        for bad in [
            vec!["--edit".to_string()],
            vec!["--edit=".to_string()],
            vec!["--edit".to_string(), "--no-output-schema".to_string()],
            vec![
                "--edit".to_string(),
                "/p".to_string(),
                "--edit".to_string(),
                "/q".to_string(),
            ],
        ] {
            assert!(parse_mcp_args(&bad).is_err(), "{bad:?}");
        }
        let pm = parsed_for(&["mcp", "--edit", "/p"]);
        assert!(pm.globals.session.is_none());
        match pm.invocation {
            Invocation::Mcp(args) => {
                let path = args.edit.as_deref().expect("--edit");
                // Component-wise: Windows normalises the leading '/' to the current drive.
                assert!(path.is_absolute() && path.ends_with("p"), "{path:?}");
                assert!(!args.no_output_schema);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// The parsed `--edit` value is the absolute form of /p.
    fn assert_eq_edit(parsed: &Result<McpArgs, CliError>) {
        let path = parsed.as_ref().unwrap().edit.as_deref().expect("--edit");
        assert!(path.is_absolute() && path.ends_with("p"), "{path:?}");
    }

    #[test]
    fn double_dash_stops_global_extraction() {
        let p = parsed_for(&["session.ping", "--", "--session", "literal"]);
        assert_eq!(p.globals.session, None);
        match p.invocation {
            Invocation::Run { cmd, args } => {
                assert_eq!(cmd, "session.ping");
                assert_eq!(args, vec!["--", "--session", "literal"]);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn rejects_conflicting_global_flags() {
        let err = err_for(&["--session", "a", "daemon", "stop", "--session", "b"]);
        assert_eq!(err.code, "PARSE_ERROR");
        assert!(err.message.contains("conflicting --session"));

        // Identical duplicate is allowed.
        let ok = parsed_for(&["--session", "a", "daemon", "stop", "--session", "a"]);
        assert_eq!(ok.globals.session.as_deref(), Some("a"));
    }

    #[test]
    fn equals_style_and_help() {
        let parsed = parsed_for(&["--session=hero", "--runtime-dir=/tmp/rt", "session.info"]);
        assert_eq!(parsed.globals.session.as_deref(), Some("hero"));
        assert_eq!(
            parsed.globals.runtime_dir.as_deref(),
            Some(std::path::Path::new("/tmp/rt"))
        );
        assert!(matches!(
            parsed_for(&["--help"]).invocation,
            Invocation::Help
        ));
        assert!(matches!(parsed_for(&[]).invocation, Invocation::Help));
    }

    #[test]
    fn translates_job_aliases() {
        match parsed_for(&["job", "wait", "--job-id", "j1"]).invocation {
            Invocation::Run { cmd, args } => {
                assert_eq!(cmd, "job.wait");
                assert_eq!(args, vec!["--job-id".to_string(), "j1".to_string()]);
            }
            other => panic!("unexpected invocation: {other:?}"),
        }
        let err = parse(&["job".to_string()]).expect_err("missing subcommand");
        assert_eq!(err.code, "PARSE_ERROR");
        assert_eq!(err.exit, 2);
    }

    #[test]
    fn parses_request_key_and_session_list() {
        let list = parsed_for(&["session.list", "--json"]);
        assert!(
            matches!(list.invocation, Invocation::SessionList(ref args) if args == &["--json"])
        );
        let keyed = parsed_for(&["--request-key", "open-1", "session.reset", "--width", "320"]);
        assert_eq!(keyed.globals.request_key.as_deref(), Some("open-1"));
        assert!(
            matches!(keyed.invocation, Invocation::Run { ref cmd, .. } if cmd == "session.reset")
        );
        let err = err_for(&["--request-key", "a", "session.reset", "--request-key", "b"]);
        assert!(
            err.message.contains("conflicting --request-key"),
            "{}",
            err.message
        );
        assert_eq!(
            err_for(&["--request-key", "", "session.reset"]).code,
            "PARSE_ERROR"
        );
        assert_eq!(
            err_for(&["--request-key", "caf\u{e9}", "session.reset"]).code,
            "VALIDATION_ERROR"
        );
        assert!(matches!(
            parsed_for(&["session.list", "--help"]).invocation,
            Invocation::SubHelp(_)
        ));
    }

    #[test]
    fn rejects_unknown_global_flag() {
        let err = parse(&["--nope".to_string(), "session.ping".to_string()]).expect_err("unknown");
        assert_eq!(err.exit, 2);
    }

    #[test]
    fn script_sends_the_file_as_path_and_passes_flags() {
        let path = std::env::temp_dir().join(format!("ba-script-args-{}.js", std::process::id()));
        std::fs::write(&path, "return 1 + 1 // a=b").unwrap();
        let file = path.to_string_lossy().to_string();
        let parsed = parsed_for(&["script", &file, "--timeout_ms", "50"]);
        let flag_first = parsed_for(&["script", "--background", &file]);
        let path_list = std::env::join_paths(["k1", "rel/k2"]).unwrap();
        let path_list = path_list.to_str().unwrap();
        let with_paths = parsed_for(&["script", &file, "--module_paths", path_list, "--root=r"]);
        let path_flag = format!("--path={}", std::fs::canonicalize(&path).unwrap().display());
        std::fs::remove_file(&path).ok();
        match with_paths.invocation {
            Invocation::Run { args, .. } => {
                assert_eq!(args.len(), 3, "{args:?}");
                assert_eq!(args[0], path_flag);
                let modules: Vec<PathBuf> =
                    serde_json::from_str(args[1].strip_prefix("--module_paths=").unwrap()).unwrap();
                assert_eq!(modules.len(), 2, "{modules:?}");
                // Component-wise: Windows normalises '/' to '\' in the absolute paths.
                assert!(
                    modules[0].is_absolute() && modules[0].ends_with("k1"),
                    "{modules:?}"
                );
                assert!(
                    modules[1].is_absolute() && modules[1].ends_with("rel/k2"),
                    "{modules:?}"
                );
                let root = Path::new(args[2].strip_prefix("--root=").unwrap());
                assert!(root.is_absolute() && root.ends_with("r"), "{root:?}");
            }
            other => panic!("expected script.run, got {other:?}"),
        }
        match flag_first.invocation {
            Invocation::Run { args, .. } => {
                // The daemon reads the file: only its path is sent.
                assert_eq!(args, vec![&path_flag, "--background"]);
            }
            other => panic!("expected script.run, got {other:?}"),
        }
        match parsed.invocation {
            Invocation::Run { cmd, args } => {
                assert_eq!(cmd, "script.run");
                assert_eq!(args, vec![&path_flag, "--timeout_ms", "50"]);
            }
            other => panic!("expected script.run, got {other:?}"),
        }
        match parsed_for(&["script", "--code", "return 2"]).invocation {
            Invocation::Run { cmd, args } => {
                assert_eq!(cmd, "script.run");
                assert_eq!(args, vec!["--code", "return 2"]);
            }
            other => panic!("expected script.run, got {other:?}"),
        }
        // A text block's name passes straight through: the daemon reads it from the open file.
        match parsed_for(&["script", "--text", "Build"]).invocation {
            Invocation::Run { cmd, args } => {
                assert_eq!(cmd, "script.run");
                assert_eq!(args, vec!["--text", "Build"]);
            }
            other => panic!("expected script.run, got {other:?}"),
        }
    }

    /// Windows spellings are values, never flags: a drive letter starts with a letter, and a
    /// backslash-separated path must not be split or normalised on a Unix host either.
    #[test]
    fn windows_style_paths_are_taken_whole() {
        let socket = r"C:\Users\baku test\AppData\Local\baku\sessions\default.sock";
        let parsed = parsed_for(&["--socket", socket, "--no-start", "session.ping"]);
        assert_eq!(parsed.globals.socket.as_deref(), Some(Path::new(socket)));
        assert!(parsed.globals.no_start);
        let runtime = r"\\server\share\baku runtime";
        let parsed = parsed_for(&["--runtime-dir", runtime, "session.info"]);
        assert_eq!(
            parsed.globals.runtime_dir.as_deref(),
            Some(Path::new(runtime))
        );
    }

    #[test]
    fn home_relative_global_paths_are_expanded() {
        let Some(home) = ba_protocol::platform::home_dir() else {
            return;
        };
        let parsed = parsed_for(&["--runtime-dir", "~/rt", "session.info"]);
        let runtime = home.join("rt");
        assert_eq!(
            parsed.globals.runtime_dir.as_deref(),
            Some(runtime.as_path())
        );
        let parsed = parsed_for(&["--socket", "~/.baku/s.sock", "session.info"]);
        let socket = home.join(".baku/s.sock");
        assert_eq!(parsed.globals.socket.as_deref(), Some(socket.as_path()));
    }

    #[cfg(windows)]
    #[test]
    fn windows_module_path_lists_use_semicolons() {
        let value = path_value("module_paths", r"C:\kit;D:\more").unwrap();
        let paths: Vec<String> = serde_json::from_str(&value).unwrap();
        assert_eq!(paths, [r"C:\kit", r"D:\more"].map(str::to_string).to_vec());
    }

    /// `ba worker ...` is its own invocation, so its verbs never reach the registry or take a
    /// command's typed flags; its usage is the CLI's own text.
    #[cfg(feature = "farm")]
    #[test]
    fn worker_verbs_are_read_before_registry_dispatch() {
        let parsed = parsed_for(&["worker", "join", "-"]);
        match parsed.invocation {
            Invocation::Worker(args) => assert_eq!(args, vec!["join", "-"]),
            other => panic!("expected worker, got {other:?}"),
        }
        let parsed = parsed_for(&["--session", "film", "worker", "host", "abc"]);
        assert_eq!(parsed.globals.session.as_deref(), Some("film"));
        assert!(matches!(parsed.invocation, Invocation::Worker(ref a) if a == &["host", "abc"]));

        match parsed_for(&["worker", "--help"]).invocation {
            Invocation::SubHelp(text) => assert!(text.contains("ba worker join")),
            other => panic!("expected worker help, got {other:?}"),
        }
        // Under feature `farm` the word stays reserved: no registry command may swallow it.
        assert!(ba_spec::SpecRegistry::find_command("worker").is_none());
    }

    #[cfg(not(feature = "farm"))]
    #[test]
    fn worker_is_unknown_without_the_farm_feature() {
        let parsed = parsed_for(&["worker", "join"]);
        assert!(matches!(parsed.invocation, Invocation::Run { ref cmd, .. } if cmd == "worker"));
    }

    /// "ba fluid ..." is its own invocation, so its verbs never reach registry dispatch: the
    /// word adds no command, and its usage is the CLI's own text.
    #[test]
    fn fluid_verbs_are_read_before_registry_dispatch() {
        match parsed_for(&["fluid", "presets"]).invocation {
            Invocation::Fluid(args) => assert_eq!(args, vec!["presets"]),
            other => panic!("expected fluid, got {other:?}"),
        }
        let solve = [
            "solve",
            "--scene",
            "blood",
            "--preset",
            "arterial_blood",
            "--res",
            "96x64x96",
            "--frames",
            "2",
            "--particles",
            "1000",
            "--out-dir",
            "/tmp/fluid-out",
            "--format",
            "ply",
            "--no-mesh",
        ];
        let mut argv = vec!["fluid"];
        argv.extend_from_slice(&solve);
        let parsed = parsed_for(&argv);
        match parsed.invocation {
            Invocation::Fluid(args) => assert_eq!(args, solve),
            other => panic!("expected fluid solve, got {other:?}"),
        }
        // Global flags may still stand anywhere while the fluid verbs stay verbatim.
        let parsed = parsed_for(&["--pretty", "fluid", "bench", "--scene", "fireball"]);
        assert!(parsed.globals.pretty);
        assert!(
            matches!(parsed.invocation, Invocation::Fluid(ref args) if args == &["bench", "--scene", "fireball"])
        );

        for help in [&["fluid", "--help"][..], &["fluid", "solve", "--help"][..]] {
            match parsed_for(help).invocation {
                Invocation::SubHelp(text) => {
                    assert!(text.contains("Usage: ba fluid"));
                    assert!(text.contains("  presets"));
                    assert!(text.contains("  solve"));
                    assert!(text.contains("  bench"));
                }
                other => panic!("expected fluid help, got {other:?}"),
            }
        }
        // No registry command is named "fluid": the MCP catalog gains nothing.
        assert!(ba_spec::SpecRegistry::find_command("fluid").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_relative_paths_are_made_absolute() {
        let path = absolute(r"C:shots\main.js");
        assert!(path.is_absolute(), "{path:?}");
        assert!(path.to_string_lossy().ends_with(r"shots\main.js"));
    }
}
