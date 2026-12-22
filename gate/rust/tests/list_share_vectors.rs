use omb_gate::list_share::{cut_text, fit_tool_list_to_share, is_tool, unfit_note};
use serde_json::Value;

mod common;
use common::unpack;

#[test]
fn fits_the_shared_tool_lists_into_their_shares_as_tool_list_share_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/tool-list-share.vectors.json"
    );
    let vectors = unpack(serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap());
    let mut wrong: Vec<String> = Vec::new();
    let (mut checked, mut logged) = (0, 0);
    for cut in vectors["cuts"].as_array().unwrap() {
        let text = cut["text"].as_str().unwrap();
        let max = usize::try_from(cut["max"].as_u64().unwrap()).unwrap();
        let gave = cut_text(text, max);
        if gave.as_deref() != cut["cut"].as_str() {
            wrong.push(format!(
                "{text:?} cut to {max}: gave {gave:?}, want {}",
                cut["cut"]
            ));
        }
    }
    for (at, list) in vectors["lists"].as_array().unwrap().iter().enumerate() {
        let tools = list["tools"].as_array().unwrap();
        for fit in list["shares"].as_array().unwrap() {
            let share = usize::try_from(fit["share"].as_u64().unwrap()).unwrap();
            let (fitted, log): (Vec<Value>, Vec<String>) = if tools.iter().all(is_tool) {
                let fitted = fit_tool_list_to_share(tools, share);
                let log = if fitted.fits {
                    Vec::new()
                } else {
                    vec![unfit_note(&fitted, share)]
                };
                (fitted.tools, log)
            } else {
                (tools.clone(), Vec::new())
            };
            checked += 1;
            logged += log.len();
            let wanted_log: Vec<&str> = fit["log"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if log != wanted_log {
                wrong.push(format!(
                    "list {at} in {share} bytes: logged {log:?}\n  want {wanted_log:?}"
                ));
            }
            let wanted = fit["fitted"].as_array().unwrap();
            if fitted.len() != wanted.len() {
                wrong.push(format!(
                    "list {at} in {share} bytes: {} tools, want {}",
                    fitted.len(),
                    wanted.len()
                ));
            }
            for (tool, want) in fitted.iter().zip(wanted) {
                if serde_json::to_string(tool).unwrap() != serde_json::to_string(want).unwrap() {
                    wrong.push(format!(
                        "list {at} in {share} bytes:\n  gave {tool}\n  want {want}"
                    ));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(
        checked > 20 && logged > 3,
        "only {checked} fits and {logged} log lines were read"
    );
}
