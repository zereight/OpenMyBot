use serde_json::{Value, json};

use crate::browser_launch::{EXTERNAL_BROWSER_DENIAL, opens_browser_window};
use crate::guardrail_log::record_observations;
use crate::guardrails::{Tool, format_block, parse_raw_tool_identity, read_policy_file};
use crate::json;

/// The policy file named after `--rules`, when one is named.
pub fn rules_arg(args: &[String]) -> Option<&str> {
    let at = args.iter().position(|arg| arg == "--rules")?;
    args.get(at + 1)
        .map(String::as_str)
        .filter(|path| !path.trim().is_empty())
}

pub fn unreadable_payload() -> String {
    format_block("policy-input-error", "Tool hook payload could not be read.")
}

fn invalid_payload() -> String {
    format_block("policy-input-error", "Tool hook payload is not valid JSON.")
}

/// Why the bot's rules block this call, or nothing when they let it through. A policy that cannot be loaded blocks.
fn block_reason(rules_path: Option<&str>, tool_name: &str, input: &Value) -> Option<String> {
    let Some(rules_path) = rules_path else {
        return Some(format_block(
            "policy-load-error",
            "Missing guardrail policy path.",
        ));
    };
    let policy = match read_policy_file(rules_path) {
        Ok(policy) => policy,
        Err(error) => return Some(format_block("policy-load-error", &error)),
    };
    let tool = parse_raw_tool_identity(tool_name);
    let verdict = policy.evaluate(tool, input);
    if matches!(tool, Tool::Native(_)) {
        record_observations(policy.log.as_ref(), tool, &verdict);
    }
    verdict
        .blocking
        .map(|rule| format_block(&rule.id, &rule.message))
}

/// Why a `PreToolUse` hook payload is denied. A payload that is another event, or names no tool, is let through;
/// one that cannot be read or parsed is denied.
pub fn tool_guard_denial(payload: Option<&str>, rules_path: Option<&str>) -> Option<String> {
    let Some(payload) = payload else {
        return Some(unreadable_payload());
    };
    let Some(payload) = json::parse(payload) else {
        return Some(invalid_payload());
    };
    if payload.get("hook_event_name").and_then(Value::as_str) != Some("PreToolUse") {
        return None;
    }
    let tool_name = payload.get("tool_name").and_then(Value::as_str)?;
    block_reason(
        rules_path,
        tool_name,
        payload.get("tool_input").unwrap_or(&Value::Null),
    )
}

/// Why a `PreToolUse` hook payload is denied for opening a browser window. Whatever cannot be read is let through.
pub fn browser_guard_denial(payload: Option<&str>) -> Option<&'static str> {
    let payload = json::parse(payload?)?;
    if payload.get("hook_event_name").and_then(Value::as_str) != Some("PreToolUse") {
        return None;
    }
    let tool_name = payload.get("tool_name").and_then(Value::as_str)?;
    opens_browser_window(tool_name, payload.get("tool_input").unwrap_or(&Value::Null))
        .then_some(EXTERNAL_BROWSER_DENIAL)
}

/// What Claude Code and Codex read as a denied `PreToolUse`.
pub fn denial_output(reason: &str) -> String {
    format!(
        "{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":{}}}}}",
        json::stringify(reason)
    )
}

/// Why a `pre_bash` hook payload is refused. Anything that is not a `pre_bash` event with a command is refused.
pub fn freehand_guard_refusal(payload: Option<&str>, rules_path: Option<&str>) -> Option<String> {
    let Some(payload) = payload else {
        return Some(unreadable_payload());
    };
    let Some(payload) = json::parse(payload) else {
        return Some(invalid_payload());
    };
    let command = payload
        .get("command")
        .and_then(Value::as_str)
        .filter(|_| payload.get("event").and_then(Value::as_str) == Some("pre_bash"));
    let Some(command) = command else {
        return Some(invalid_payload());
    };
    block_reason(rules_path, "bash", &json!({ "command": command }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_path_is_the_argument_after_rules() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            rules_arg(&args(&["tool-guard", "--rules", "/p.json"])),
            Some("/p.json")
        );
        for list in [
            &["tool-guard"][..],
            &["--rules"],
            &["--rules", " "],
            &["--rule", "/p.json"],
        ] {
            assert_eq!(rules_arg(&args(list)), None, "{list:?}");
        }
    }

    #[test]
    fn a_denial_is_the_json_a_pre_tool_use_hook_prints() {
        let printed: Value = serde_json::from_str(&denial_output("no \"x\"\n")).unwrap();
        assert_eq!(
            printed,
            json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "no \"x\"\n" } })
        );
    }

    #[test]
    fn the_tool_guard_lets_other_events_through_and_denies_what_it_cannot_read() {
        assert_eq!(tool_guard_denial(None, None), Some(unreadable_payload()));
        assert_eq!(
            tool_guard_denial(Some("{nope"), None),
            Some(invalid_payload())
        );
        for payload in [
            r#"{"hook_event_name":"Stop","tool_name":"Bash"}"#,
            r#"{"hook_event_name":"PreToolUse","tool_name":7}"#,
            r#"{"hook_event_name":"PreToolUse"}"#,
            "null",
            "[]",
        ] {
            assert_eq!(tool_guard_denial(Some(payload), None), None, "{payload}");
        }
        assert_eq!(
            tool_guard_denial(
                Some(r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#),
                None
            ),
            Some(format_block(
                "policy-load-error",
                "Missing guardrail policy path."
            ))
        );
    }

    #[test]
    fn the_freehand_guard_refuses_anything_but_a_pre_bash_command() {
        assert_eq!(
            freehand_guard_refusal(None, None),
            Some(unreadable_payload())
        );
        for payload in [
            "{nope",
            "null",
            r#"{"event":"post_bash","command":"ls"}"#,
            r#"{"event":"pre_bash","command":["ls"]}"#,
            r#"{"event":"pre_bash"}"#,
        ] {
            assert_eq!(
                freehand_guard_refusal(Some(payload), None),
                Some(invalid_payload()),
                "{payload}"
            );
        }
        assert_eq!(
            freehand_guard_refusal(Some(r#"{"event":"pre_bash","command":"ls"}"#), None),
            Some(format_block(
                "policy-load-error",
                "Missing guardrail policy path."
            ))
        );
    }
}
