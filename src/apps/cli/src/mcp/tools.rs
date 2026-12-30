use super::{
    super::simulator::{choose, list as simulators, offered},
    app::App,
    client::{after_upload, Client, Problem, Target},
    files::{Arrival, Source},
    video::Video,
};
use crate::cli::render;
use base64::{engine::general_purpose::STANDARD, Engine};
use canaveral_sdk::{Body, ListOptions};
use serde_json::{json, Map, Value};
use std::{path::PathBuf, time::Duration};
use tokio::time::{sleep, timeout, Instant};
use uuid::Uuid;

const MAX_FILE_BYTES: u64 = 8 * 1024;
const MAX_WAIT_MS: u64 = 30_000;
const MAX_TEXT: u64 = 4096;
/// The most rows or columns of a terminal.
const MAX_CELLS: u64 = 1000;
/// A terminal ends after this long without input and output.
const TERMINAL_IDLE_MS: u64 = 300_000;
const MAX_NUMBER: u64 = 9_007_199_254_740_991;
const POLL: Duration = Duration::from_millis(250);
/// The longest crash report that is passed on.
const MAX_REPORT: usize = 256 * 1024;
const TARGET_LABEL: &str = "Untrusted target output";

fn integer(min: u64, max: u64) -> Value {
    json!({"type":"integer","minimum":min,"maximum":max})
}

fn degrees(most: u64) -> Value {
    json!({"type":"number","minimum":-(most as i64),"maximum":most})
}

fn string(min: u64, max: u64) -> Value {
    json!({"type":"string","minLength":min,"maxLength":max})
}

fn array(items: Value, limit: u64) -> Value {
    json!({"type":"array","maxItems":limit,"items":items})
}

fn variables() -> Value {
    json!({"type":"object","maxProperties":32,"propertyNames":string(1,128),"additionalProperties":string(0,MAX_TEXT)})
}

/// A path on the computer of the agent.
fn here(description: &str) -> Value {
    json!({"type":"string","minLength":1,"maxLength":MAX_TEXT,"description":description})
}

fn choices(values: &[&str]) -> Value {
    json!({"type":"string","enum":values})
}

fn object(fields: &[(&str, Value, bool)]) -> Value {
    let properties: Map<String, Value> = fields
        .iter()
        .map(|(name, schema, _)| ((*name).into(), schema.clone()))
        .collect();
    let required: Vec<_> = fields
        .iter()
        .filter(|(_, _, required)| *required)
        .map(|(name, _, _)| name)
        .collect();
    json!({"type":"object","additionalProperties":false,"properties":properties,"required":required})
}

fn id() -> Value {
    json!({"type":"string","minLength":36,"maxLength":36,"format":"uuid"})
}

fn tool(name: &str, description: &str, fields: &[(&str, Value, bool)]) -> Value {
    json!({"name":name,"description":description,"inputSchema":object(fields)})
}

fn target_tool(
    name: &str,
    description: &str,
    fields: &[(&str, Value, bool)],
    mutating: bool,
) -> Value {
    let mut scoped = vec![
        ("requestId", id(), true),
        ("leaseId", id(), true),
        ("channel", id(), true),
    ];
    if mutating {
        scoped.push(("operationId", id(), true));
        if !name.starts_with("lifecycle_") {
            scoped.push(("mutation", integer(1, MAX_NUMBER - 1), true));
        }
    }
    scoped.extend_from_slice(fields);
    tool(name, description, &scoped)
}

pub(super) fn list() -> &'static [Value] {
    use std::sync::OnceLock;
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(build_list)
}

fn build_list() -> Vec<Value> {
    let path = || ("path", string(1, MAX_TEXT), true);
    let cursor = || ("cursor", string(1, MAX_TEXT), false);
    let limit = |max| ("limit", integer(1, max), true);
    let boolean = || json!({"type":"boolean"});
    let generation = || ("generation", integer(1, MAX_NUMBER), true);
    let request_id = || ("requestId", id(), true);
    let session = || ("session", integer(1, MAX_NUMBER), true);
    let output_wait = || {
        let wait = json!({"type":"integer","minimum":100,"maximum":MAX_WAIT_MS,"description":
            "How long to wait for output. Default: 1000."});
        ("waitMs", wait, false)
    };
    let app = || ("app", string(1, 256), true);
    let operation = || ("operationId", id(), true);
    vec![
        tool(
            "environment_request",
            "Submit an ephemeral environment request.",
            &[
                request_id(),
                operation(),
                (
                    "kind",
                    choices(&[
                        "linux_sandbox",
                        "desktop",
                        "mobile_device",
                        "browser_session",
                    ]),
                    true,
                ),
                ("image", string(1, 512), true),
                ("imageSource", choices(&["installation", "registry"]), true),
                ("architecture", string(1, 64), true),
                (
                    "workloadKind",
                    choices(&["general", "macos_guest", "ios_simulator"]),
                    true,
                ),
                (
                    "resources",
                    object(
                        &[
                            "cpuMillicores",
                            "memoryBytes",
                            "diskBytes",
                            "gpuMemoryBytes",
                        ]
                        .map(|field| (field, integer(0, MAX_NUMBER), true)),
                    ),
                    true,
                ),
                ("durationSeconds", integer(1, u32::MAX.into()), true),
                (
                    "access",
                    json!({"type":"array","items":choices(&["internet","project_services","tunnel"]),"maxItems":3,"uniqueItems":true}),
                    true,
                ),
                ("priority", integer(0, 7), false),
                ("level", integer(1, 10_000), false),
                ("preemptible", boolean(), true),
                ("pauseAtEnd", boolean(), false),
                ("queueTtlSeconds", integer(1, 86_400), false),
            ],
        ),
        tool(
            "environment_status",
            "Read an environment request.",
            &[request_id()],
        ),
        tool(
            "environment_wait",
            "Wait for ready, paused or a terminal state, up to 30 seconds.",
            &[request_id(), ("timeoutMs", integer(1, MAX_WAIT_MS), true)],
        ),
        tool(
            "environment_renew",
            "Extend an environment lease.",
            &[
                request_id(),
                operation(),
                generation(),
                ("ttlSeconds", integer(1, 86_400), true),
            ],
        ),
        tool(
            "environment_release",
            "Release an environment lease.",
            &[request_id(), operation(), generation()],
        ),
        tool(
            "environment_pause",
            "Stop an environment and its programs. Keep its files until lease.keptUntil. Its lease key ends.",
            &[request_id(), operation(), generation()],
        ),
        tool(
            "environment_resume",
            "Start a paused environment again with its files once there is room. Start any programs again after it boots.",
            &[request_id(), operation(), generation()],
        ),
        tool(
            "environment_cancel",
            "Cancel a waiting request.",
            &[request_id(), operation(), generation()],
        ),
        tool(
            "environment_list",
            "List requests visible in the configured project.",
            &[cursor(), ("limit", integer(1, 50), false)],
        ),
        tool(
            "simulator_list",
            "List the iPhone and iPad simulators that Macs lend to this project.",
            &[],
        ),
        tool(
            "simulator_borrow",
            "Request a new iPhone or iPad simulator on a Mac. Wait for it with environment_wait \
             and give it back with environment_release; its apps and data go away then or when \
             its time is up.",
            &[
                request_id(),
                operation(),
                (
                    "device",
                    json!({"type":"string","minLength":1,"maxLength":128,"description":
                        "iPhone, iPad or a device from simulator_list. Default: iPhone."}),
                    false,
                ),
                (
                    "ios",
                    json!({"type":"string","minLength":1,"maxLength":32,"description":
                        "iOS version, such as 27 or 27.3. Default: the newest there is."}),
                    false,
                ),
                ("minutes", integer(1, 1440), true),
            ],
        ),
        tool(
            "capabilities_list",
            "Discover the lease channel, advertised operations and limits.",
            &[request_id(), ("leaseId", id(), true)],
        ),
        target_tool(
            "files_list",
            "List files at a target path.",
            &[("path", string(0, MAX_TEXT), true), cursor(), limit(200)],
            false,
        ),
        target_tool("files_stat", "Read target file metadata.", &[path()], false),
        target_tool(
            "files_read",
            "Read up to 8192 bytes at an offset. Binary data is base64.",
            &[
                path(),
                ("offset", integer(0, MAX_NUMBER), true),
                limit(MAX_FILE_BYTES),
            ],
            false,
        ),
        target_tool(
            "files_write",
            "Write up to 8192 decoded bytes to a target file.",
            &[
                path(),
                ("data", string(0, MAX_FILE_BYTES.div_ceil(3) * 4), true),
                ("replace", boolean(), true),
                ("mode", integer(0, 0o777), true),
            ],
            true,
        ),
        target_tool(
            "files_upload",
            "Copy a file from this computer to the target. Reserves this mutation and the ones \
             before nextMutation in the answer.",
            &[
                (
                    "file",
                    here("Absolute path of the file on this computer."),
                    true,
                ),
                path(),
                ("replace", boolean(), true),
                ("mode", integer(0, 0o777), true),
            ],
            true,
        ),
        target_tool(
            "files_download",
            "Copy a target file to this computer. Reserves this mutation and the ones before \
             nextMutation in the answer.",
            &[
                path(),
                (
                    "file",
                    here("Absolute path on this computer, in a directory that exists."),
                    true,
                ),
                (
                    "replace",
                    json!({"type":"boolean","description":
                        "Whether to replace a file with that name on this computer."}),
                    true,
                ),
            ],
            true,
        ),
        target_tool("files_delete", "Delete a target file.", &[path()], true),
        target_tool(
            "ports_open",
            "Open a TCP port of a program on the target, such as a test website, on this \
             computer. Only programs on this computer can connect to the address in the \
             answer. waiting is true if no program on the target answered the last connection.",
            &[
                ("port", integer(1, 65_535), true),
                (
                    "localPort",
                    json!({"type":"integer","minimum":1,"maximum":65_535,"description":
                        "Port on this computer. Default: a free one."}),
                    false,
                ),
            ],
            false,
        ),
        tool(
            "ports_close",
            "Close a port that ports_open opened, and its connections.",
            &[
                request_id(),
                ("leaseId", id(), true),
                ("port", integer(1, 65_535), true),
            ],
        ),
        target_tool(
            "commands_run",
            "Run a program on the lease and return its command ID. Optionally wait for a result.",
            &[
                ("program", string(1, MAX_TEXT), true),
                ("args", array(string(0, MAX_TEXT), 64), true),
                ("env", variables(), true),
                ("cwd", string(0, MAX_TEXT), true),
                ("stdin", string(0, MAX_FILE_BYTES.div_ceil(3) * 4), true),
                ("timeout_ms", integer(1, 300_000), true),
                ("waitMs", integer(1, MAX_WAIT_MS), false),
            ],
            true,
        ),
        target_tool(
            "commands_inspect",
            "Read a command result from byte offsets.",
            &[
                ("command", integer(1, MAX_NUMBER), true),
                ("stdout", integer(0, MAX_NUMBER), true),
                ("stderr", integer(0, MAX_NUMBER), true),
            ],
            false,
        ),
        target_tool(
            "commands_cancel",
            "Cancel a target command.",
            &[("command", integer(1, MAX_NUMBER), true)],
            true,
        ),
        target_tool(
            "terminal_open",
            "Run a program in a terminal, such as /bin/sh, and return its session and first \
             output. It ends after five minutes without input and output, or after an hour.",
            &[
                ("program", string(1, MAX_TEXT), true),
                ("args", array(string(0, MAX_TEXT), 64), true),
                ("env", variables(), true),
                ("cwd", string(0, MAX_TEXT), true),
                ("rows", integer(1, MAX_CELLS), true),
                ("cols", integer(1, MAX_CELLS), true),
                output_wait(),
            ],
            true,
        ),
        target_tool(
            "terminal_read",
            "Wait for output of a terminal from a byte cursor. Go on at offset plus size. A \
             higher offset than your cursor means that older output is gone. eof means that \
             the program ended.",
            &[
                session(),
                ("cursor", integer(0, MAX_NUMBER), true),
                output_wait(),
            ],
            false,
        ),
        target_tool(
            "terminal_write",
            "Type text into a terminal. Enter is \\r and Ctrl+C is \\u0003. If fewer bytes \
             are in the answer than in your text, the program is not reading: send the rest \
             later.",
            &[session(), ("text", string(1, MAX_TEXT), true)],
            true,
        ),
        target_tool(
            "terminal_resize",
            "Change the size of a terminal.",
            &[
                session(),
                ("rows", integer(1, MAX_CELLS), true),
                ("cols", integer(1, MAX_CELLS), true),
            ],
            true,
        ),
        target_tool(
            "terminal_close",
            "End a terminal and the programs in it.",
            &[session()],
            true,
        ),
        target_tool(
            "display_screenshot",
            "Open one view, capture a PNG, then close it. Reserves this mutation and the next.",
            &[],
            true,
        ),
        target_tool(
            "input_pointer",
            "Send pointer coordinates and buttons.",
            &[
                ("x", integer(0, 1280), true),
                ("y", integer(0, 1024), true),
                ("buttons", integer(0, 127), true),
            ],
            true,
        ),
        target_tool(
            "display_record_start",
            "Start a video of the screen. It ends after ten minutes at the latest.",
            &[],
            true,
        ),
        target_tool(
            "display_record_stop",
            "Stop a video and save it as an MP4 file.",
            &[
                ("recording", integer(1, MAX_NUMBER), true),
                (
                    "file",
                    json!({"type":"string","minLength":1,"maxLength":MAX_TEXT,"description":
                        "Absolute path on this computer of a new file."}),
                    true,
                ),
            ],
            true,
        ),
        target_tool(
            "input_keys",
            "Press or release named keys.",
            &[
                ("codes", array(string(1, 64), 32), true),
                ("pressed", boolean(), true),
            ],
            true,
        ),
        target_tool(
            "input_text",
            "Send text to the target.",
            &[("text", string(1, MAX_TEXT), true)],
            true,
        ),
        target_tool(
            "input_gestures",
            "Move fingers over a touch screen in the pixels of display_screenshot. One point is a \
             tap; more points are a swipe, each at its time.",
            &[(
                "points",
                array(
                    object(&[
                        ("touch", integer(0, 9), true),
                        ("x", integer(0, 1280), true),
                        ("y", integer(0, 1024), true),
                        ("time_ms", integer(0, 10_000), true),
                    ]),
                    256,
                ),
                true,
            )],
            true,
        ),
        target_tool(
            "accessibility_tree",
            "Read the buttons, texts and other elements on the screen.",
            &[cursor(), limit(200)],
            false,
        ),
        target_tool(
            "accessibility_query",
            "Find elements on the screen by a part of their name or by their role.",
            &[("selector", string(1, 256), true), cursor(), limit(200)],
            false,
        ),
        target_tool(
            "accessibility_act",
            "Press an element that accessibility_tree or accessibility_query returned. After the \
             screen has changed, read it again.",
            &[
                ("node", string(1, 128), true),
                ("action", choices(&["press"]), true),
            ],
            true,
        ),
        target_tool(
            "apps_install",
            "Install an app built for the iOS simulator. Reserves this mutation and the ones \
             before nextMutation in the answer.",
            &[(
                "file",
                here(
                    "Absolute path on this computer of a .app directory, an .ipa, or a .app in \
                     a zip or tar.gz.",
                ),
                true,
            )],
            true,
        ),
        target_tool(
            "apps_list",
            "List the installed apps.",
            &[cursor(), limit(200)],
            false,
        ),
        target_tool("apps_launch", "Open an app.", &[app()], true),
        target_tool("apps_terminate", "Close an app.", &[app()], true),
        target_tool("apps_remove", "Remove an app and its data.", &[app()], true),
        target_tool(
            "apps_open",
            "Open a web address or a link of an installed app.",
            &[("link", string(1, MAX_TEXT), true)],
            true,
        ),
        target_tool(
            "apps_notify",
            "Deliver a push message to an app.",
            &[
                app(),
                (
                    "payload",
                    json!({"type":"string","minLength":2,"maxLength":4096,"description":
                        "JSON with an aps object, such as {\"aps\":{\"alert\":\"Hello\"}}."}),
                    true,
                ),
            ],
            true,
        ),
        target_tool(
            "apps_log",
            "Read the newest lines that an app wrote to the system's log. What it only prints is \
             not in there. Give the cursor of the answer back to read on.",
            &[app(), cursor(), limit(128)],
            false,
        ),
        target_tool(
            "apps_crashes",
            "List the crashes on the device, the newest first.",
            &[cursor(), limit(128)],
            false,
        ),
        target_tool(
            "apps_crash",
            "Read the report of a crash.",
            &[("crash", string(1, 128), true)],
            false,
        ),
        target_tool(
            "device_controls",
            "List the buttons, settings and permissions that the device has.",
            &[],
            false,
        ),
        target_tool(
            "device_press",
            "Press a button of the device.",
            &[
                (
                    "button",
                    choices(&["home", "lock", "siri", "volume_up", "volume_down"]),
                    true,
                ),
                ("hold_ms", integer(0, 10_000), false),
            ],
            true,
        ),
        target_tool(
            "device_rotation",
            "Turn the device.",
            &[(
                "value",
                choices(&[
                    "portrait",
                    "portrait_upside_down",
                    "landscape_left",
                    "landscape_right",
                ]),
                true,
            )],
            true,
        ),
        target_tool(
            "device_appearance",
            "Choose the light or the dark appearance.",
            &[("value", choices(&["light", "dark"]), true)],
            true,
        ),
        target_tool(
            "device_language",
            "Choose the language and the region of the apps that are opened after this.",
            &[
                (
                    "language",
                    json!({"type":"string","minLength":2,"maxLength":35,"description":
                        "Such as nl or zh-Hans."}),
                    true,
                ),
                (
                    "region",
                    json!({"type":"string","minLength":2,"maxLength":3,"description":"Such as NL."}),
                    false,
                ),
            ],
            true,
        ),
        target_tool(
            "device_location",
            "Choose where the device believes it is.",
            &[
                ("latitude", degrees(90), true),
                ("longitude", degrees(180), true),
            ],
            true,
        ),
        target_tool(
            "device_permission",
            "Allow or refuse an app something, as a person would when it asks.",
            &[
                app(),
                (
                    "permission",
                    choices(&[
                        "camera",
                        "contacts",
                        "location",
                        "microphone",
                        "notifications",
                        "photos",
                    ]),
                    true,
                ),
                ("allowed", boolean(), true),
            ],
            true,
        ),
        target_tool("lifecycle_start", "Start the target.", &[], true),
        target_tool("lifecycle_stop", "Stop the target.", &[], true),
        target_tool("lifecycle_restart", "Restart the target.", &[], true),
    ]
}

fn valid(schema: &Value, value: &Value) -> bool {
    if let Some(choices) = schema["enum"].as_array() {
        return choices.contains(value);
    }
    match schema["type"].as_str() {
        Some("boolean") => value.is_boolean(),
        Some("integer") => value.as_u64().is_some_and(|number| {
            (schema["minimum"].as_u64().unwrap()..=schema["maximum"].as_u64().unwrap())
                .contains(&number)
        }),
        Some("number") => value.as_f64().is_some_and(|number| {
            (schema["minimum"].as_f64().unwrap()..=schema["maximum"].as_f64().unwrap())
                .contains(&number)
        }),
        Some("string") => value.as_str().is_some_and(|text| {
            (schema["minLength"].as_u64().unwrap_or(0)..=schema["maxLength"].as_u64().unwrap())
                .contains(&(text.len() as u64))
                && (schema["format"] != "uuid" || Uuid::parse_str(text).is_ok())
        }),
        Some("array") => value.as_array().is_some_and(|items| {
            items.len() as u64 <= schema["maxItems"].as_u64().unwrap()
                && items.iter().all(|item| valid(&schema["items"], item))
                && (schema["uniqueItems"] != true
                    || items
                        .iter()
                        .enumerate()
                        .all(|(index, item)| !items[..index].contains(item)))
        }),
        Some("object") => value.as_object().is_some_and(|fields| {
            if let Some(properties) = schema["properties"].as_object() {
                schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|key| fields.contains_key(key.as_str().unwrap()))
                    && fields.iter().all(|(key, value)| {
                        properties
                            .get(key)
                            .is_some_and(|schema| valid(schema, value))
                    })
            } else {
                fields.len() as u64 <= schema["maxProperties"].as_u64().unwrap()
                    && fields.iter().all(|(key, value)| {
                        valid(&schema["propertyNames"], &json!(key))
                            && valid(&schema["additionalProperties"], value)
                    })
            }
        }),
        _ => false,
    }
}

type ToolValue = Result<Value, Problem>;

fn tool_success(data: Value, target: bool) -> Value {
    let text = if target {
        format!("{TARGET_LABEL}\n{data}")
    } else {
        data.to_string()
    };
    json!({"content":[{"type":"text","text":text}],"structuredContent":
        if target {json!({"source":TARGET_LABEL,"value":data})} else {json!({"value":data})}})
}

fn tool_error(error: Problem) -> Value {
    let mut details = json!({"code":error.code});
    for (field, value) in [
        ("status", json!(error.status)),
        ("operationId", json!(error.operation_id)),
        ("apiCode", json!(error.api_code)),
        ("retryAfter", json!(error.retry_after)),
    ] {
        if !value.is_null() {
            details[field] = value;
        }
    }
    json!({"isError":true,"content":[{"type":"text","text":details.to_string()}],"structuredContent":details})
}

pub(super) async fn call(client: &Client, params: Value) -> Result<Value, (i32, &'static str)> {
    let name = params["name"]
        .as_str()
        .ok_or((-32602, "Invalid tool name"))?;
    let definition = list()
        .iter()
        .find(|tool| tool["name"] == name)
        .ok_or((-32602, "Unknown tool"))?;
    let args = params["arguments"]
        .as_object()
        .ok_or((-32602, "Invalid tool arguments"))?;
    if params.as_object().is_none_or(|fields| {
        fields
            .keys()
            .any(|key| !matches!(key.as_str(), "name" | "arguments" | "_meta"))
    }) || !valid(&definition["inputSchema"], &params["arguments"])
    {
        return Err((-32602, "Invalid tool arguments"));
    }
    let outcome = if name.starts_with("simulator_") {
        simulator(client, name, args).await
    } else if name.starts_with("environment_") {
        environment(client, name, args.clone()).await.map(|value| {
            if name == "environment_request" {
                requested(value)
            } else {
                tool_success(value, false)
            }
        })
    } else {
        capability(client, name, args.clone()).await
    };
    Ok(outcome.unwrap_or_else(tool_error))
}

fn requested(value: Value) -> Value {
    if value["state"] != "refused" {
        return tool_success(value, false);
    }
    let code = value["refusal"].as_str().unwrap_or("api_error");
    let mut error = tool_error(Problem::local(code));
    error["structuredContent"]["value"] = value;
    error
}

async fn simulator(client: &Client, name: &str, args: &Map<String, Value>) -> ToolValue {
    let (api, organisation, project) = (&client.api, client.organisation, client.project);
    let choices = client
        .environment(api.list_ephemeral_choices(organisation, project), None)
        .await?;
    let offered = offered(&choices);
    if name == "simulator_list" {
        return Ok(tool_success(json!({"items": simulators(&offered)}), false));
    }
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let chosen = match choose(&offered, text("device").unwrap_or("iPhone"), text("ios")) {
        Ok(chosen) => chosen,
        Err(answer) => {
            let details = json!({"code": "simulator_not_available", "message": answer});
            return Ok(
                json!({"isError":true,"content":[{"type":"text","text":answer}],
                "structuredContent":details}),
            );
        }
    };
    let minutes = args["minutes"].as_u64().expect("validated minutes") as u32;
    let mut args = args.clone();
    let request = take_id(&mut args, "requestId").expect("validated request ID");
    let operation = take_id(&mut args, "operationId");
    let body = Body::raw(chosen.request(minutes));
    let call = api.submit_ephemeral(organisation, project, request, body);
    client.environment(call, operation).await.map(requested)
}

fn take_id(args: &mut Map<String, Value>, key: &str) -> Option<Uuid> {
    args.remove(key)
        .and_then(|value| Uuid::parse_str(value.as_str()?).ok())
}

fn warned(mut request: Value) -> Value {
    let mut warnings = Vec::new();
    if let Some(warning) = render::lost_environment(&request) {
        warnings.push(warning);
    }
    if let Some((wiped, true)) = render::wipe(&request) {
        warnings.push(format!("Its files are {wiped}. Resume it to keep them."));
    }
    if !warnings.is_empty() {
        request["warning"] = warnings.join(" ").into();
    }
    request
}

async fn environment(client: &Client, name: &str, mut args: Map<String, Value>) -> ToolValue {
    let (api, organisation, project) = (&client.api, client.organisation, client.project);
    if name == "environment_list" {
        let read_limit = args.get("limit").and_then(Value::as_u64);
        let options = ListOptions {
            cursor: args
                .get("cursor")
                .and_then(Value::as_str)
                .map(str::to_owned),
            limit: read_limit.map(|limit| limit as u16),
        };
        let call = api.list_ephemeral(organisation, project, options);
        return client.environment(call, None).await;
    }
    let request = take_id(&mut args, "requestId").expect("validated request ID");
    let operation = take_id(&mut args, "operationId");
    match name {
        "environment_status" => {
            let mut shown = client.status(request).await?;
            if matches!(shown["state"].as_str(), Some("waiting" | "resuming")) {
                let call = api.explain_ephemeral(organisation, project, request);
                if let Some(why) = client
                    .environment(call, None)
                    .await
                    .ok()
                    .as_ref()
                    .and_then(render::waiting_because)
                {
                    shown["waitingBecause"] = why.into();
                }
            }
            Ok(warned(shown))
        }
        "environment_wait" => {
            let time = Duration::from_millis(args["timeoutMs"].as_u64().unwrap());
            timeout(time, async {
                loop {
                    let state = client.status(request).await?;
                    match state["state"].as_str() {
                        Some("waiting" | "admitted" | "pausing" | "resuming")
                            if state["lease"]["silentSince"].is_null() =>
                        {
                            sleep(POLL).await;
                        }
                        Some(_) => return Ok(warned(state)),
                        None => return Err(Problem::local("invalid_api_response")),
                    }
                }
            })
            .await
            .unwrap_or_else(|_| Err(Problem::local("wait_timeout")))
        }
        "environment_request" => {
            let call = api.submit_ephemeral(organisation, project, request, Body::raw(args.into()));
            client.environment(call, operation).await
        }
        "environment_renew" => {
            let call = api.renew_ephemeral(organisation, project, request, Body::raw(args.into()));
            client.environment(call, operation).await
        }
        "environment_pause" => {
            let call = api.pause_ephemeral(organisation, project, request, Body::raw(args.into()));
            let paused = client.environment(call, operation).await?;
            // Its key ended with the pause. After a resume it gets another.
            client.forget_ended(request, &paused).await;
            Ok(paused)
        }
        "environment_resume" => {
            let call = api.resume_ephemeral(organisation, project, request, Body::raw(args.into()));
            let resumed = client.environment(call, operation).await?;
            // It can have paused by itself, which ended its key as well.
            client.forget_ended(request, &resumed).await;
            Ok(resumed)
        }
        "environment_release" | "environment_cancel" => {
            let call = if name == "environment_release" {
                api.release_ephemeral(organisation, project, request, Body::raw(args.into()))
            } else {
                api.cancel_ephemeral(organisation, project, request, Body::raw(args.into()))
            };
            let ended = client.environment(call, operation).await?;
            client.forget_ended(request, &ended).await;
            Ok(ended)
        }
        _ => unreachable!("tool dispatch and schema are paired"),
    }
}

async fn capability(client: &Client, name: &str, mut args: Map<String, Value>) -> ToolValue {
    let request = take_id(&mut args, "requestId").expect("validated request ID");
    let lease = take_id(&mut args, "leaseId").expect("validated lease ID");
    let channel = take_id(&mut args, "channel");
    let id = take_id(&mut args, "operationId");
    let mutation = args.remove("mutation").and_then(|value| value.as_u64());
    let wait = args.remove("waitMs").and_then(|value| value.as_u64());
    let read_limit = args.get("limit").and_then(Value::as_u64);
    for key in ["data", "stdin"] {
        if let Some(data) = args.get(key).and_then(Value::as_str) {
            let decoded = STANDARD
                .decode(data)
                .map_err(|_| Problem::local("invalid_request"))?;
            if decoded.len() > MAX_FILE_BYTES as usize {
                return Err(Problem::local("limit_exceeded"));
            }
        }
    }
    let port = |key: &str| {
        args.get(key)
            .and_then(Value::as_u64)
            .map(|port| port as u16)
    };
    if name == "ports_close" {
        let port = port("port").expect("validated port");
        let closed = client.close_port(request, lease, port).await;
        return Ok(tool_success(json!({"closed": closed}), false));
    }
    let target = client.target(request, lease).await?;
    if name == "capabilities_list" {
        return Ok(tool_success(target.advertisement().await?, false));
    }
    let channel = channel.expect("validated channel");
    if name == "ports_open" {
        let (port, wanted) = (port("port").expect("validated port"), port("localPort"));
        let opened = target.open_port(channel, port, wanted).await?;
        return Ok(tool_success(opened, false));
    }
    let (capability, action) = name.split_once('_').expect("capability tool name");
    let operation = format!("{capability}.{action}");
    if capability == "device" {
        return device(&target, channel, action, mutation, id, args).await;
    }
    if capability == "terminal" {
        let wait = Duration::from_millis(wait.unwrap_or(1000));
        return terminal(&target, channel, action, mutation, id, args, wait).await;
    }
    let mut data = match name {
        "commands_inspect" => target.inspect(channel, Value::Object(args)).await?,
        "display_screenshot" => return screenshot(&target, channel, mutation.unwrap(), id).await,
        "apps_install" => return install(&target, channel, mutation.unwrap(), id, &args).await,
        "files_upload" => return upload(&target, channel, mutation.unwrap(), id, args).await,
        "files_download" => return download(&target, channel, mutation.unwrap(), id, &args).await,
        "display_record_start" => {
            let start = json!({"step": "start"});
            target
                .invoke_slowly(channel, "display.record", mutation, start, id)
                .await?
        }
        "display_record_stop" => {
            let recording = args["recording"].as_u64().expect("validated recording");
            let file = PathBuf::from(args["file"].as_str().expect("validated path"));
            let video = Video::create(file)?;
            let bytes = target
                .recording(channel, mutation.unwrap(), id, recording, video)
                .await?;
            json!({ "bytes": bytes })
        }
        "apps_crash" => crash(&target, channel, &args).await?,
        _ if matches!(capability, "apps" | "accessibility") || name == "input_gestures" => {
            let args = Value::Object(args);
            target
                .invoke_slowly(channel, &operation, mutation, args, id)
                .await?
        }
        _ => {
            target
                .invoke(channel, &operation, mutation, Value::Object(args), id)
                .await?
        }
    };
    match name {
        "files_read" => {
            data = byte_range(
                &data,
                read_limit.expect("validated read limit") as usize,
                false,
            )?
        }
        "commands_run" => {
            if let Some(ms) = wait {
                let command = data["command"]
                    .as_u64()
                    .ok_or_else(|| Problem::local("invalid_api_response"))?;
                match command_wait(&target, channel, command, ms).await {
                    Ok(Some(value)) => data["result"] = value,
                    Ok(None) => {}
                    Err(error) => data["inspectionError"] = json!(error.code),
                }
            }
        }
        "commands_inspect" => command_output(&mut data)?,
        _ => {}
    }
    clean_json(&mut data);
    Ok(tool_success(data, true))
}

async fn terminal(
    target: &Target<'_>,
    channel: Uuid,
    action: &str,
    mutation: Option<u64>,
    id: Option<Uuid>,
    mut args: Map<String, Value>,
    wait: Duration,
) -> ToolValue {
    let read = async |session: u64, cursor: u64| {
        let output = target.terminal(channel, session, cursor, wait).await?;
        byte_range(&output, MAX_FILE_BYTES as usize, true)
    };
    let operation = format!("terminal.{action}");
    let done = match action {
        "read" => {
            let number = |key: &str| args[key].as_u64().expect("validated number");
            read(number("session"), number("cursor")).await?
        }
        "open" => {
            let (rows, cols) = (args.remove("rows"), args.remove("cols"));
            args.insert("stdin".into(), json!(""));
            args.insert("timeout_ms".into(), json!(TERMINAL_IDLE_MS));
            let open = json!({"process": args, "rows": rows, "cols": cols});
            let mut opened = target
                .invoke(channel, &operation, mutation, open, id)
                .await?;
            let session = opened["session"].as_u64();
            let session = session.ok_or_else(|| Problem::local("invalid_api_response"))?;
            // A terminal that nobody reads at first ends after half a minute.
            match read(session, 0).await {
                Ok(output) => opened["output"] = output,
                Err(error) => opened["readError"] = json!(error.code),
            }
            opened
        }
        "write" => {
            let text = args.remove("text").expect("validated text");
            let text = text.as_str().expect("validated text");
            args.insert("data".into(), json!(STANDARD.encode(text)));
            // The API takes what a person types only on a stream.
            target
                .invoke_slowly(channel, &operation, mutation, args.into(), id)
                .await?
        }
        _ => {
            target
                .invoke(channel, &operation, mutation, args.into(), id)
                .await?
        }
    };
    Ok(tool_success(done, true))
}

/// A device that lacks a control is no failure of the call, so the answer says what the
/// device has instead.
async fn device(
    target: &Target<'_>,
    channel: Uuid,
    action: &str,
    mutation: Option<u64>,
    id: Option<Uuid>,
    mut args: Map<String, Value>,
) -> ToolValue {
    let controls = async || {
        target
            .invoke_slowly(channel, "device.controls", None, json!({}), None)
            .await
    };
    let operation = match action {
        "controls" => return Ok(tool_success(controls().await?, true)),
        "press" => {
            args.entry("hold_ms").or_insert(json!(0));
            "device.press"
        }
        setting => {
            args.insert("setting".into(), json!(setting));
            "device.set"
        }
    };
    let done = target
        .invoke_slowly(channel, operation, mutation, Value::Object(args), id)
        .await;
    match done {
        Err(problem) if problem.code == "capability_unsupported" => {
            let controls = controls().await.map_err(|_| problem)?;
            Ok(tool_success(
                json!({"done": false, "reason": "This device does not have that control.",
                    "controls": controls}),
                true,
            ))
        }
        done => done.map(|_| tool_success(json!({"done": true}), true)),
    }
}

async fn crash(target: &Target<'_>, channel: Uuid, args: &Map<String, Value>) -> ToolValue {
    let invalid = || Problem::local("invalid_api_response");
    let mut report = Vec::new();
    loop {
        let read = json!({"crash": args["crash"], "offset": report.len(), "limit": 32 * 1024});
        let part = target
            .invoke_slowly(channel, "apps.crash", None, read, None)
            .await?;
        let data = part["data"].as_str().ok_or_else(invalid)?;
        let data = STANDARD.decode(data).map_err(|_| invalid())?;
        report.extend_from_slice(&data);
        if part["eof"] == true {
            break;
        }
        if data.is_empty() || report.len() > MAX_REPORT {
            return Err(Problem::local("result_limit_exceeded"));
        }
    }
    serde_json::from_slice(&report).map_err(|_| invalid())
}

/// The numbers that this takes depend on the app's size, so every answer after the first
/// step names the next free one.
async fn install(
    target: &Target<'_>,
    channel: Uuid,
    mutation: u64,
    id: Option<Uuid>,
    args: &Map<String, Value>,
) -> ToolValue {
    let file = here_path(&args["file"]);
    let app = tokio::task::spawn_blocking(move || App::open(&file)).await;
    let app = app.map_err(|_| Problem::local("app_not_readable"))??;
    let next = free(after_upload(mutation, app.source.bytes, true))?;
    let id = id.expect("validated operation ID");
    let installed = target.install(channel, mutation, app, id).await;
    Ok(numbered(installed, next))
}

async fn upload(
    target: &Target<'_>,
    channel: Uuid,
    mutation: u64,
    id: Option<Uuid>,
    mut args: Map<String, Value>,
) -> ToolValue {
    let file = here_path(&args.remove("file").expect("validated path"));
    let source = tokio::task::spawn_blocking(move || Source::open(&file)).await;
    let source = source.map_err(|_| Problem::local("file_not_readable"))??;
    let sent = json!({"bytes": source.bytes, "sha256": source.sha256});
    let next = free(after_upload(mutation, source.bytes, false))?;
    let id = id.expect("validated operation ID");
    let done = target.upload(channel, mutation, source, args.into(), id);
    Ok(numbered(done.await.map(|_| sent), next))
}

async fn download(
    target: &Target<'_>,
    channel: Uuid,
    mutation: u64,
    id: Option<Uuid>,
    args: &Map<String, Value>,
) -> ToolValue {
    let next = free(mutation + 2)?;
    let file = here_path(&args["file"]);
    let replace = args["replace"].as_bool().expect("validated choice");
    // Nothing is asked of the target for a file that cannot be kept here.
    let arrival = tokio::task::spawn_blocking(move || Arrival::prepare(&file, replace)).await;
    let arrival = arrival.map_err(|_| Problem::local("file_not_writable"))??;
    let path = args["path"].as_str().expect("validated path");
    let id = id.expect("validated operation ID");
    let done = target.download(channel, mutation, path, arrival, id).await;
    let saved = done.map(|file| json!({"bytes": file.bytes, "sha256": file.sha256}));
    Ok(numbered(saved, next))
}

fn here_path(value: &Value) -> PathBuf {
    PathBuf::from(value.as_str().expect("validated path"))
}

fn free(next: u64) -> Result<u64, Problem> {
    if next > MAX_NUMBER {
        return Err(Problem::local("invalid_request"));
    }
    Ok(next)
}

/// The answer of a tool that took several numbers, with the next free one.
fn numbered(result: Result<Value, Problem>, next: u64) -> Value {
    match result {
        Ok(mut value) => {
            clean_json(&mut value);
            value["nextMutation"] = json!(next);
            tool_success(value, true)
        }
        Err(problem) => {
            let mut error = tool_error(problem);
            error["structuredContent"]["nextMutation"] = json!(next);
            error["content"][0]["text"] = json!(error["structuredContent"].to_string());
            error
        }
    }
}

async fn command_wait(
    target: &Target<'_>,
    channel: Uuid,
    command: u64,
    ms: u64,
) -> Result<Option<Value>, Problem> {
    let until = Instant::now() + Duration::from_millis(ms);
    let waiting = async {
        loop {
            let mut result = target
                .inspect(channel, json!({"command":command,"stdout":0,"stderr":0}))
                .await?;
            if result["state"] != "running" {
                command_output(&mut result)?;
                return Ok(Some(result));
            }
            sleep(POLL).await;
        }
    };
    timeout(until.saturating_duration_since(Instant::now()), waiting)
        .await
        .unwrap_or(Ok(None))
}

fn command_output(result: &mut Value) -> Result<(), Problem> {
    for stream in ["stdout", "stderr"] {
        result[stream] = byte_range(&result[stream], MAX_FILE_BYTES as usize, true)?;
    }
    Ok(())
}

async fn screenshot(
    target: &Target<'_>,
    channel: Uuid,
    mutation: u64,
    id: Option<Uuid>,
) -> ToolValue {
    let open = target
        .invoke(
            channel,
            "display.open",
            Some(mutation),
            json!({"max_width":1280,"max_height":1024}),
            id,
        )
        .await?;
    let view = open["view"]
        .as_u64()
        .filter(|view| *view != 0)
        .ok_or_else(|| Problem::local("invalid_api_response"))?;
    let image = target.screenshot(channel, view).await;
    let close = target
        .invoke(
            channel,
            "display.close",
            Some(mutation + 1),
            json!({"view":view}),
            id,
        )
        .await;
    let image = image?;
    close?;
    if contains_credential(&image) {
        return Err(Problem::local("credential_in_target_output"));
    }
    Ok(json!({"content":[{"type":"text","text":TARGET_LABEL},
        {"type":"image","data":STANDARD.encode(&image),"mimeType":"image/png"}]}))
}

fn contains_credential(data: &[u8]) -> bool {
    [b"cnv_key_".as_slice(), b"cnv_lease_", b"cnv_session_"]
        .iter()
        .any(|prefix| data.windows(prefix.len()).any(|part| part == *prefix))
}

fn byte_range(data: &Value, limit: usize, page: bool) -> ToolValue {
    let encoded = data["data"]
        .as_str()
        .ok_or_else(|| Problem::local("invalid_api_response"))?;
    if !page && encoded.len() > limit.div_ceil(3) * 4 {
        return Err(Problem::local("result_limit_exceeded"));
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| Problem::local("invalid_api_response"))?;
    if !page && bytes.len() > limit {
        return Err(Problem::local("result_limit_exceeded"));
    }
    if contains_credential(&bytes) {
        return Err(Problem::local("credential_in_target_output"));
    }
    let available = bytes.len().min(limit);
    let offset = data["offset"]
        .as_u64()
        .ok_or_else(|| Problem::local("invalid_api_response"))?;
    let eof = data["eof"]
        .as_bool()
        .ok_or_else(|| Problem::local("invalid_api_response"))?;
    // A page can end inside a character. The next one then starts with it.
    let whole = match std::str::from_utf8(&bytes) {
        Err(error) if page && error.error_len().is_none() && error.valid_up_to() > 0 => {
            &bytes[..error.valid_up_to()]
        }
        _ => &bytes[..],
    };
    let (encoding, content, size) = match std::str::from_utf8(whole) {
        Ok(text) if !text.contains('\0') => {
            let text = &text[..text.floor_char_boundary(available)];
            ("text", strip_controls(text), text.len())
        }
        _ => ("base64", STANDARD.encode(&bytes[..available]), available),
    };
    Ok(json!({
        "offset":offset,"eof":eof && size == bytes.len(),"size":size,"encoding":encoding,"data":content
    }))
}

fn clean_json(value: &mut Value) {
    match value {
        Value::String(text) => *text = strip_controls(text),
        Value::Array(values) => values.iter_mut().for_each(clean_json),
        Value::Object(fields) => {
            for (key, mut value) in std::mem::take(fields) {
                clean_json(&mut value);
                fields.insert(strip_controls(&key), value);
            }
        }
        _ => {}
    }
}

fn strip_controls(input: &str) -> String {
    let mut output = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        let sequence = if c == '\u{1b}' {
            chars.next().unwrap_or('\0')
        } else {
            c
        };
        match sequence {
            '[' if c == '\u{1b}' => {
                consume_csi(&mut chars);
            }
            '\u{9b}' => consume_csi(&mut chars),
            ']' | 'P' | 'X' | '^' | '_' if c == '\u{1b}' => consume_string(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => consume_string(&mut chars),
            _ if c == '\u{1b}' => {
                if (' '..='/').contains(&sequence) {
                    while chars.next_if(|next| (' '..='/').contains(next)).is_some() {}
                    chars.next_if(|next| ('0'..='~').contains(next));
                }
            }
            _ if !c.is_control() || matches!(c, '\n' | '\t') => output.push(c),
            _ => {}
        }
    }
    output
}

fn consume_csi(chars: &mut impl Iterator<Item = char>) {
    for c in chars {
        if ('@'..='~').contains(&c) {
            break;
        }
    }
}

fn consume_string(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) {
    while let Some(c) = chars.next() {
        if matches!(c, '\u{7}' | '\u{9c}') || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_pointer_buttons_stay_within_the_display_adapter() {
        let pointer = list()
            .iter()
            .find(|tool| tool["name"] == "input_pointer")
            .unwrap();
        let buttons = &pointer["inputSchema"]["properties"]["buttons"];
        // The RFB adapter refuses a pointer event with a button mask above 0x7f.
        assert!(valid(buttons, &json!(0)));
        assert!(valid(buttons, &json!(0x7f)));
        assert!(!valid(buttons, &json!(0x80)));
        assert!(!valid(buttons, &json!(255)));
    }

    #[test]
    fn mcp_warns_before_the_files_of_a_paused_environment_are_wiped() {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let warning = |state: &str, days: u64| {
            let until = now + days * 86_400 + 60;
            let shown = warned(json!({"state": state, "lease": {"keptUntil": until}}));
            shown.get("warning").cloned()
        };
        let text = "Its files are wiped in 2 d. Resume it to keep them.";
        assert_eq!(warning("paused", 2), Some(text.into()));
        assert_eq!(warning("paused", 10), None);
        assert_eq!(warning("destroyed", 2), None);
    }

    #[test]
    fn mcp_warns_when_a_machine_stops_polling_or_is_fenced() {
        let until = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() + 60;
        let shown = warned(json!({
            "state": "paused",
            "lease": {"silentSince": 1, "keptUntil": until},
        }));
        let warning = shown["warning"].as_str().unwrap();
        assert!(warning.contains("since 1970-01-01 00:00:01 UTC"));
        assert!(warning.contains("may be gone"));
        assert!(warning.contains("release it and request another"));
        assert!(warning.contains("Resume it to keep them."));
        let fenced = warned(json!({"state": "destroyed", "lease": {"fenced": true}}));
        assert_eq!(
            fenced["warning"],
            "Its machine is gone, and the environment and its files are gone with it."
        );
    }

    #[tokio::test]
    async fn mcp_status_explains_waiting_even_when_control_cannot_always_explain() {
        use canaveral_sdk::testing::{FakeApi, FakeResponse};
        let fake = FakeApi::new();
        let client = Client::for_test(&fake);
        let request = json!({"requestId": Uuid::nil()});
        let args = request.as_object().unwrap();
        for (state, response, why) in [
            (
                "waiting",
                FakeResponse::new(200, json!({"fits": false, "reason": "unavailable"})),
                Some("No machine can take the request now."),
            ),
            (
                "resuming",
                FakeResponse::new(200, json!({"fits": false, "reason": "platform_mismatch"})),
                Some("No machine has KVM."),
            ),
            (
                "waiting",
                FakeResponse::new(200, json!({"fits": true, "reason": null})),
                None,
            ),
            ("waiting", FakeResponse::problem(503, "unavailable"), None),
        ] {
            fake.reply(
                "getEphemeral",
                FakeResponse::new(200, json!({"state": state})),
            );
            fake.reply("explainEphemeral", response);
            let shown = environment(&client, "environment_status", args.clone())
                .await
                .unwrap();
            assert_eq!(shown["waitingBecause"].as_str(), why);
        }
        let wait = json!({"requestId": Uuid::nil(), "timeoutMs": 1_000});
        fake.reply(
            "getEphemeral",
            FakeResponse::new(
                200,
                json!({"state": "admitted", "lease": {"silentSince": 1}}),
            ),
        );
        let shown = environment(
            &client,
            "environment_wait",
            wait.as_object().unwrap().clone(),
        )
        .await
        .unwrap();
        assert!(shown["warning"].as_str().unwrap().contains("may be gone"));
        assert_eq!(
            fake.requests()
                .iter()
                .filter(|sent| sent.operation == "explainEphemeral")
                .count(),
            4,
        );
    }

    #[test]
    fn a_latitude_is_a_place_on_earth() {
        for place in [json!(-90), json!(52.5), json!(90)] {
            assert!(valid(&degrees(90), &place), "{place}");
        }
        for nowhere in [json!(-90.5), json!(91), json!("52.5")] {
            assert!(!valid(&degrees(90), &nowhere), "{nowhere}");
        }
    }
}
