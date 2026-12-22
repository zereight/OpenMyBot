use omb_gate::apps::{
    AppObserver, MountError, Report, app_report_body, parse_app_mount, tool_ui_resource,
    with_ui_extension,
};
use serde_json::{Value, json};

mod common;
use common::unpack;

#[test]
fn reports_the_shared_app_calls_as_mcp_app_observer_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/mcp-app-observer.vectors.json"
    );
    let vectors = unpack(serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap());
    let list = |key: &str| vectors[key].as_array().unwrap();
    let mut wrong: Vec<String> = Vec::new();
    let mut checked = 0;
    let mut check = |what: String, gave: Value, want: &Value| {
        checked += 1;
        if serde_json::to_string(&gave).unwrap() != serde_json::to_string(want).unwrap() {
            wrong.push(format!("{what}\n  gave {gave}\n  want {want}"));
        }
    };
    for vector in list("mounts") {
        let raw = vector["raw"].as_str().unwrap();
        let read = match parse_app_mount(raw) {
            Ok(_) | Err(MountError::Https) => json!(true),
            Err(MountError::Invalid) => Value::Null,
        };
        check(format!("mount {raw}"), read, &vector["mount"]);
    }
    for vector in list("extensions") {
        check(
            format!("extension of {}", vector["params"]),
            with_ui_extension(vector.get("params")),
            &vector["extended"],
        );
    }
    for vector in list("resources") {
        check(
            format!("resource of {}", vector["tool"]),
            json!(tool_ui_resource(&vector["tool"])),
            &vector["uri"],
        );
    }
    let mount = parse_app_mount(
        r#"{"server":"board","harnessUrl":"http://127.0.0.1:8799","token":"t","extension":true}"#,
    )
    .unwrap();
    for (at, run) in list("observed").iter().enumerate() {
        let mut observer = AppObserver::new(mount.clone());
        if let Some(initialized) = run.get("initialized") {
            observer.initialized(Some(initialized));
        }
        observer.listed(list("tools"));
        let mut log = Vec::new();
        for (call, want) in list("calls").iter().zip(run["bodies"].as_array().unwrap()) {
            let body = match observer.returned(call.get("params"), &call["result"]) {
                Some(Report::Send(body)) => json!(body),
                Some(Report::TooLarge(line)) => {
                    log.push(line);
                    Value::Null
                }
                None => Value::Null,
            };
            check(format!("run {at}: {}", call["params"]), body, want);
        }
        check(format!("run {at}: log"), json!(log), &run["log"]);
    }
    for vector in list("sized") {
        let max = usize::try_from(vector["max"].as_u64().unwrap()).unwrap();
        check(
            format!("a report in {max} bytes"),
            json!(app_report_body(vector["report"].as_object().unwrap(), max)),
            &vector["body"],
        );
    }
    assert!(
        wrong.is_empty(),
        "{} of {checked} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(checked > 150, "only {checked} vectors were read");
}
