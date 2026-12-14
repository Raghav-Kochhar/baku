use crate::schema::{CommandExample, CommandPlane, CommandSpec};
use serde_json::{Value, json};

const JOB_STATUSES: [&str; 5] = ["queued", "running", "succeeded", "failed", "cancelled"];

const JOB_REQUIRED: [&str; 18] = [
    "job_id",
    "name",
    "cmd",
    "kind",
    "state",
    "queue_position",
    "progress",
    "frames_done",
    "total_frames",
    "frame",
    "stage",
    "cancel_requested",
    "session_id",
    "created_at",
    "started_at",
    "finished_at",
    "elapsed_ms",
    "queued_ms",
];

fn job_fields() -> serde_json::Map<String, Value> {
    match json!({
        "job_id": {"type": "string", "minLength": 1, "description": "Opaque job id returned by the command that enqueued the job."},
        "name": {"type": "string", "description": "Caller-supplied job_name from submit; \"\" when unnamed."},
        "cmd": {"type": "string", "description": "Command name the job runs."},
        "kind": {"type": "string", "enum": ["command", "selftest"], "description": "Job flavour: a normal command, or a daemon.selftest job."},
        "state": {"type": "string", "enum": JOB_STATUSES, "description": "State flow: queued -> running -> succeeded | failed | cancelled. Terminal states are sticky."},
        "queue_position": {"type": ["integer", "null"], "minimum": 0, "description": "0 when the job is next to run; null once running or finished."},
        "progress": {"type": "number", "minimum": 0, "maximum": 1, "description": "Fraction complete, frame- or step-based."},
        "frames_done": {"type": "integer", "minimum": 0, "description": "Frames, or steps for non-render jobs, completed so far."},
        "total_frames": {"type": "integer", "minimum": 0, "description": "0 when the job is not frame-based."},
        "frame": {"type": "integer", "description": "Last frame or step recorded in progress; 0 before the first progress event."},
        "stage": {"type": "string", "description": "Current stage label: queued, running, kernel_compile (waiting for Cycles GPU kernels), gpu_wait (queued for GPU admission; gpu_queue says where), step, render, cancelling, succeeded, failed, cancelled."},
        "cancel_requested": {"type": "boolean", "description": "True once a cancel request was accepted; a running job may still be finishing it."},
        "session_id": {"type": "string", "description": "Daemon session that owns the job."},
        "created_at": {"type": "number", "description": "Unix epoch seconds when the job was enqueued."},
        "started_at": {"type": ["number", "null"], "description": "Unix epoch seconds when execution began; null while queued."},
        "finished_at": {"type": ["number", "null"], "description": "Unix epoch seconds when the job reached a terminal state."},
        "elapsed_ms": {"type": "number", "minimum": 0, "description": "Execution time, so far while running; the wait before it is queued_ms."},
        "queued_ms": {"type": "number", "minimum": 0, "description": "Time spent queued before starting."}
    }) {
        Value::Object(map) => map,
        _ => unreachable!("job_fields always builds an object"),
    }
}

fn required_fields(extra: &[&str]) -> Vec<Value> {
    JOB_REQUIRED
        .iter()
        .chain(extra.iter())
        .map(|key| Value::String((*key).to_string()))
        .collect()
}

fn job_summary_schema() -> Value {
    json!({
        "type": "object",
        "description": "One queued/running/finished job.",
        "properties": Value::Object(job_fields()),
        "required": required_fields(&[])
    })
}

fn job_error_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "code": {"type": "string", "description": "Stable error code such as BLENDER_ERROR or TIMEOUT."},
            "message": {"type": "string"},
            "fix_hint": {"type": ["string", "null"], "description": "Recovery hint when one is known."},
            "details": {"type": "object", "description": "Structured error details."}
        },
        "required": ["code", "message"]
    })
}

fn job_detail_schema() -> Value {
    let mut props = job_fields();
    props.insert(
        "params".into(),
        json!({"description": "Params the job was submitted with; job-control keys such as background and job_name are stripped."}),
    );
    props.insert(
        "result".into(),
        json!({"description": "Command result on success; null otherwise."}),
    );
    props.insert(
        "error".into(),
        json!({"anyOf": [job_error_schema(), {"type": "null"}], "description": "Error body when state is failed or cancelled."}),
    );
    let required = required_fields(&["params", "result", "error"]);
    json!({
        "type": "object",
        "description": "Full job record including result or error.",
        "properties": Value::Object(props),
        "required": required
    })
}

fn status_filter_schema() -> Value {
    let statuses: Vec<Value> = JOB_STATUSES
        .iter()
        .map(|status| Value::String((*status).to_string()))
        .collect();
    json!({
        "anyOf": [
            {"type": "string", "enum": statuses.clone()},
            {"type": "array", "items": {"type": "string", "enum": statuses}, "minItems": 1}
        ],
        "description": "Return only jobs in these states; accepts one state or a list."
    })
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            name: "job.list".into(),
            category: "job".into(),
            summary: "Lists background jobs, newest first, with state, progress and timing. → job.status: one job; job.wait: block.".into(),
            description: "Queued jobs run in submission order.\nAnswered at once even while a job runs or others are queued; a synchronous scene-plane command instead runs only after every job queued before it.\nTerminal jobs stay listed until the daemon restarts or its job history is trimmed.\njob.cancel stops a job; session.info reports the session.".into(),
            side_effects: "".into(),
            cost_hint: "Cheap; answered while jobs run.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "state": status_filter_schema(),
                    "cmd": {"type": "string", "minLength": 1, "description": "Return only jobs submitted for this command name, e.g. render.sequence."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "default": 50, "description": "Caps how many of the newest jobs are returned."}
                },
                "additionalProperties": false
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "jobs": {"type": "array", "items": job_summary_schema()},
                    "count": {"type": "integer", "minimum": 0},
                    "matched": {"type": "integer", "minimum": 0, "description": "Jobs matching the filter before limit was applied."},
                    "total": {"type": "integer", "minimum": 0, "description": "Jobs retained by the daemon."},
                    "queued": {"type": "integer", "minimum": 0},
                    "running": {"type": "integer", "minimum": 0},
                    "backend": {"type": "string", "description": "Job backend: \"ba-daemon\"; \"none\" outside a daemon."}
                },
                "required": ["jobs", "count"]
            }),
            examples: vec![
                CommandExample { params: json!({}), note: "List the newest 50 jobs.".into() },
                CommandExample { params: json!({"state": "running", "limit": 10}), note: "Show only currently running jobs.".into() },
                CommandExample { params: json!({"state": ["queued", "failed"]}), note: "Find queued work and recent failures.".into() },
            ],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Control,
        },
        CommandSpec {
            name: "job.status".into(),
            category: "job".into(),
            summary: "Return one job's record (state, progress, timing, result or error) without waiting. → job.wait: block.".into(),
            description: "Raises NOT_FOUND for an unknown job id, including after a daemon restart.\nUse job.list to find ids; job.cancel to stop a running job.".into(),
            side_effects: "".into(),
            cost_hint: "Cheap; answered while jobs run.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "job_id": {"type": "string", "minLength": 1, "description": "Job id to inspect."}
                },
                "required": ["job_id"],
                "additionalProperties": false
            }),
            result_schema: job_detail_schema(),
            examples: vec![
                CommandExample { params: json!({"job_id": "job-0007"}), note: "Read a job's progress or final result.".into() },
            ],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Control,
        },
        CommandSpec {
            name: "job.wait".into(),
            category: "job".into(),
            summary: "Blocks until a job ends or timeout_ms passes, returning its job.status record plus timed_out. → job.status: no blocking.".into(),
            description: "A timeout does not cancel the job; call again to keep waiting, or job.cancel to stop it.\nUnknown job_id raises NOT_FOUND.\nOther clients keep being served while this connection blocks.".into(),
            side_effects: "Blocks this client connection and its thread until the job ends or the deadline passes.".into(),
            cost_hint: "No CPU while waiting; returns as soon as the job ends or the deadline passes.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "job_id": {"type": "string", "minLength": 1, "description": "Job id to wait for."},
                    "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 86400000, "description": "Maximum time to wait; without it, until the job ends; 0 returns the current record immediately."},
                    "stream_progress": {"type": "boolean", "default": false, "description": "Stream ProgressEvent frames to this connection while waiting."}
                },
                "required": ["job_id"],
                "additionalProperties": false
            }),
            result_schema: {
                let mut schema = job_detail_schema();
                if let Value::Object(map) = &mut schema {
                    if let Some(Value::Object(props)) = map.get_mut("properties") {
                        props.insert(
                            "timed_out".into(),
                            json!({"type": "boolean", "description": "True when the deadline passed before the job reached a terminal state."}),
                        );
                    }
                    map.insert("required".into(), Value::Array(required_fields(&["result", "error", "timed_out"])));
                }
                schema
            },
            examples: vec![
                CommandExample { params: json!({"job_id": "job-0007", "timeout_ms": 120000}), note: "Wait up to two minutes for a render job.".into() },
                CommandExample { params: json!({"job_id": "job-0007", "timeout_ms": 0}), note: "Non-blocking poll equivalent to job.status plus timed_out.".into() },
            ],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Control,
        },
        CommandSpec {
            name: "job.cancel".into(),
            category: "job".into(),
            summary: "Cancels a queued or running background job. → job.list: job ids.".into(),
            description: "Queued jobs are marked cancelled immediately; running jobs stop at their next checkpoint (in-flight frame, finish callback, or Blender's render cancel).\nCooperative: renders, sequences and frame/step loops have checkpoints; a running command without checkpoints runs to completion and reports succeeded.\nTerminal jobs are left untouched.\nScene edits already applied by the job are not rolled back. For a hung daemon, use session.shutdown.".into(),
            side_effects: "Changes job state; a running job may write partial output files before stopping. Does not kill worker daemons.".into(),
            cost_hint: "Cheap.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "job_id": {"type": "string", "minLength": 1, "description": "Job id to cancel."}
                },
                "required": ["job_id"],
                "additionalProperties": false
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "job_id": {"type": "string"},
                    "cancelled": {"type": "boolean", "description": "True when a stop was newly requested; false for already-terminal jobs."},
                    "state": {"type": "string", "enum": JOB_STATUSES, "description": "State immediately after the request; a running job stays running until it reaches its checkpoint."}
                },
                "required": ["job_id", "cancelled", "state"]
            }),
            examples: vec![
                CommandExample { params: json!({"job_id": "job-0007"}), note: "Stop an unneeded render.".into() },
            ],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Control,
        },
    ]
}
