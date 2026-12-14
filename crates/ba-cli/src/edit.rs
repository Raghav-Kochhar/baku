//! ba edit: one transactional project edit, forwarded to ba_edit::request.

use crate::error::CliError;
use crate::output as out;
use ba_cli::args::Globals;
use ba_protocol::platform::expand_home;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const USAGE: &str = "Usage: ba edit <action> [flags]
Actions: conform, init, summary, get (show), apply, undo, redo, snapshot.save, snapshot.restore,
  snapshot.diff, deltas, build, verify, sheet, index
Flags: --project DIR|project.json (.), --rev N, --id KEY, --ops JSON|@FILE|-, --args JSON|@FILE|-,
  --rate NUM/DEN, --size WxH, --range START:END, --timeline JSON|@FILE|-, --limit N, --after N,
  --cursor TOKEN, --shot ID, --sequence NAME, --media ID, --scene ID, --name LABEL, --other LABEL
Examples:
  ba edit conform --project reel --args '{\"clips\":[{\"images\":\"frames/*.png\",\"hold_frames\":12}],\"audio\":{\"path\":\"track.wav\",\"fade_out_ms\":25}}'
  ba edit help conform
  ba edit help take.add
  ba edit init --project reel --rate 24/1 --size 1920x1080
  ba edit apply --project reel --rev 42 --id heat6 --ops '[{\"op\":\"take.pick\",\"shot\":\"impact\",\"take\":\"hot\"}]'
  ba edit snapshot.save --project reel --rev 43 --id mark1 --name draft
  ba edit undo --project reel --rev 44 --id undo1
  ba edit build --project reel --rev 45";

fn bad(message: impl Into<String>) -> CliError {
    CliError::parse(message).with_hint(USAGE)
}
fn request(tokens: &[String]) -> Result<Option<(PathBuf, Value)>, CliError> {
    if tokens.iter().any(|s| matches!(s.as_str(), "-h" | "--help")) {
        return Ok(None);
    }
    if let [help, op] = tokens
        && help == "help"
    {
        return Ok(Some((
            PathBuf::from("."),
            json!({"action":"help","args":{"op":op}}),
        )));
    }
    let first = tokens.first().map_or("", String::as_str);
    let mut i = 1;
    let mut action = first.to_ascii_lowercase();
    if action == "snapshot" {
        action = format!(
            "snapshot.{}",
            tokens
                .get(1)
                .ok_or_else(|| bad("snapshot needs save, restore or diff"))?
        );
        i += 1;
    }
    let action = match action.as_str() {
        "" | "help" | "-h" | "--help" => return Ok(None),
        "show" => "get".to_string(),
        "conform" => "build".to_string(),
        a if ba_edit::ACTIONS.contains(&a) => action,
        other => return Err(bad(format!("unknown edit action '{other}'"))),
    };
    let mut flags = HashMap::new();
    if action.starts_with("snapshot.")
        && let Some(label) = tokens.get(i).filter(|s| !s.starts_with('-'))
    {
        flags.insert("name".to_string(), label.clone());
        i += 1;
    }
    while i < tokens.len() {
        let token = &tokens[i];
        let Some(flag) = token.strip_prefix("--") else {
            return Err(bad(format!("unexpected argument '{token}'")));
        };
        let (name, inline) = flag.split_once('=').unwrap_or((flag, ""));
        let value = if inline.is_empty() {
            i += 1;
            tokens.get(i).cloned()
        } else {
            Some(inline.to_string())
        };
        let value = value
            .filter(|v| !v.is_empty() && (v == "-" || !v.starts_with("--")))
            .ok_or_else(|| bad(format!("--{name} needs a value")))?;
        if flags.insert(name.to_string(), value).is_some() {
            return Err(bad(format!("--{name} given more than once")));
        }
        i += 1;
    }
    let mut args = json!({
        "ops": flags.remove("ops").map(|v| json_arg(&v, "ops")).transpose()?,
        "timeline": flags.remove("timeline").map(|v| json_arg(&v, "timeline")).transpose()?,
        "rate": flags.remove("rate").map(|v| pair(&v, '/', "rate")).transpose()?,
        "canvas": flags.remove("size").map(|v| pair(&v, 'x', "size")).transpose()?,
        "range": flags.remove("range").map(|v| pair(&v, ':', "range")).transpose()?,
        "limit": flags.remove("limit").map(|v| number(&v, "limit")).transpose()?,
        "after": flags.remove("after").map(|v| number(&v, "after")).transpose()?,
        "cursor": flags.remove("cursor"),
        "shot": flags.remove("shot"),
        "sequence":flags.remove("sequence"),
        "scene":flags.remove("scene"),
        "media":flags.remove("media"),
        "name":flags.remove("name"),
        "other":flags.remove("other"),
        "step":flags.remove("step").map(|v|number(&v,"step")).transpose()?,
    });
    if let Some(raw) = flags.remove("args") {
        let Value::Object(map) = json_arg(&raw, "args")? else {
            return Err(bad("--args takes a JSON object"));
        };
        if let Value::Object(args) = &mut args {
            for (name, value) in map {
                if args.get(&name).is_some_and(|v| !v.is_null()) {
                    return Err(bad(format!("duplicate argument '{name}'")));
                }
                args.insert(name, value);
            }
        }
    }
    let mut args = compact(args);
    if first.eq_ignore_ascii_case("conform") {
        args = json!({"conform": args});
    }
    let input = compact(json!({
        "action": action,
        "rev": flags.remove("rev").map(|v| number(&v, "rev")).transpose()?,
        "id": flags.remove("id"),
        "args": args,
    }));
    let project = match flags.remove("project") {
        Some(value) => project_path(&value),
        None => std::env::current_dir()
            .map_err(|e| bad(format!("cannot read the current directory: {e}")))?,
    };
    if let Some(name) = flags.keys().next() {
        return Err(bad(format!("unknown flag '--{name}'")));
    }
    Ok(Some((project, input)))
}
fn compact(value: Value) -> Value {
    match value {
        Value::Object(mut map) => {
            map.retain(|_, value| !value.is_null());
            Value::Object(map)
        }
        other => other,
    }
}
fn number(value: &str, flag: &str) -> Result<u64, CliError> {
    value
        .parse()
        .map_err(|_| bad(format!("--{flag} needs a number")))
}
fn pair(value: &str, sep: char, flag: &str) -> Result<Value, CliError> {
    let split = value.split_once(sep);
    let (a, b) = split.ok_or_else(|| bad(format!("--{flag}: NUM{sep}NUM")))?;
    Ok(json!([number(a, flag)?, number(b, flag)?]))
}
fn project_path(value: &str) -> PathBuf {
    let path = expand_home(value);
    let timeline = path.file_name().is_some_and(|name| name == "project.json");
    let parent = path.parent().filter(|_| timeline);
    parent.map_or(path.clone(), |p| Path::new(".").join(p))
}
fn json_arg(value: &str, flag: &str) -> Result<Value, CliError> {
    let text = match value {
        "-" => {
            std::io::read_to_string(std::io::stdin()).map_err(|e| bad(format!("--{flag}: {e}")))?
        }
        _ if value.starts_with('@') => std::fs::read_to_string(expand_home(&value[1..]))
            .map_err(|e| bad(format!("--{flag}: {e}")))?,
        _ => value.to_string(),
    };
    serde_json::from_str(&text).map_err(|e| bad(format!("--{flag}: invalid JSON: {e}")))
}
fn failure(error: impl std::fmt::Display) -> CliError {
    CliError::new("INVALID_STATE", format!("edit failed: {error:#}")).with_hint("See ba edit help.")
}

/// Run ba edit and return the exit status.
pub(crate) fn run(globals: &Globals, tokens: &[String]) -> i32 {
    let result = match request(tokens) {
        Ok(None) => {
            out::print_text(USAGE);
            return 0;
        }
        Ok(Some((project, input))) => {
            if input["action"] == "init"
                && let Err(e) = std::fs::create_dir_all(&project)
            {
                let err = failure(e);
                out::print_error(&err, globals.pretty);
                return err.exit;
            }
            ba_edit::request(&project, input).map_err(failure)
        }
        Err(error) => Err(error),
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

#[cfg(test)]
#[test]
fn parses_flags_and_rejects_repeats() {
    let flags = ["apply", "--rev", "42", "--rate", "24/1"];
    let (_, value) = request(&flags.map(String::from)).unwrap().unwrap();
    assert_eq!(value["rev"], json!(42));
    assert_eq!(value["args"]["rate"], json!([24, 1]));
    assert!(request(&["get", "--rev", "1", "--rev", "2"].map(String::from)).is_err());
}

#[cfg(test)]
#[test]
fn conform_keeps_revision_outside_the_cut_and_rejects_ambiguous_rates() {
    let flags = [
        "conform",
        "--rev",
        "2",
        "--rate",
        "30000/1001",
        "--args",
        r#"{"clips":[{"still":"card.png","duration":30}]}"#,
    ];
    let (_, input) = request(&flags.map(String::from)).unwrap().unwrap();
    assert_eq!(
        input,
        json!({"action":"build","rev":2,"args":{"conform":{
            "rate":[30000,1001],"clips":[{"still":"card.png","duration":30}]
        }}})
    );
    let flags = ["conform", "--rate", "24/1", "--args", r#"{"rate":[25,1]}"#];
    assert!(request(&flags.map(String::from)).is_err());
}
