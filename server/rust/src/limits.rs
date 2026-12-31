//! The limits a person puts on a bot's tools. Pi enforces them inside itself, in the extension the Node server loads
//! (server/drivers/pi-mcp-extension.ts), so this server loads the same one with the same rules, and sends nothing to
//! Pi until the extension has written that it applied them. Ported: `parseToolScope` and `allowsTool` for native tools
//! (packages/phone-protocol/src/tool-scope.ts), `piToolScopeArgs` (server/drivers/pi-launch.ts) and
//! `guardrailProtectedPaths` (server/drivers/tool-guardrails-runtime.ts).

use std::path::Path;

use omb_gate::json::utf16_len;
use serde_json::{Map, Value, json};

const RESOURCE_TOOLS: [&str; 3] = [
    "list_mcp_resources",
    "list_mcp_resource_templates",
    "read_mcp_resource",
];
const NATIVE_TOOLS: [&str; 10] = [
    "read",
    "bash",
    "powershell",
    "edit",
    "write",
    "grep",
    "find",
    "ls",
    "codemode",
    "tool_search",
];
const SELECTORS_MAX: usize = 256;
const SELECTOR_MAX: usize = 1_024;

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.contains('*')
}

fn valid_server(name: &str) -> bool {
    let tail = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
    name.len() <= 32 && name.starts_with(|c: char| c.is_ascii_lowercase()) && name.chars().all(tail)
}

fn valid_selector(selector: &str) -> bool {
    if utf16_len(selector) > SELECTOR_MAX || selector.chars().any(|c| c < ' ' || c == '\u{7f}') {
        return false;
    }
    if let Some(name) = selector.strip_prefix("native:") {
        return name == "*" || valid_name(name);
    }
    let Some((server, name)) = selector
        .strip_prefix("mcp:")
        .and_then(|rest| rest.split_once(':'))
    else {
        return false;
    };
    valid_server(server) && (name == "*" || valid_name(name))
}

#[derive(Default)]
struct Scope {
    allow: Option<Vec<String>>,
    deny: Vec<String>,
}

impl Scope {
    /// The scope as the extension will read it back, without repeated selectors.
    fn parse(value: &Value) -> Result<(Self, Value), String> {
        let invalid = || "the bot's tool selection is invalid".to_owned();
        let mut scope = Self::default();
        let mut written = Map::new();
        for (key, list) in value.as_object().ok_or_else(invalid)? {
            let list = list.as_array().filter(|list| list.len() <= SELECTORS_MAX);
            let mut kept: Vec<String> = Vec::new();
            for selector in list.ok_or_else(invalid)? {
                let selector = selector.as_str().filter(|text| valid_selector(text));
                let selector = selector.ok_or_else(invalid)?.to_owned();
                if !kept.contains(&selector) {
                    kept.push(selector);
                }
            }
            written.insert(key.clone(), json!(kept));
            match key.as_str() {
                "allow" => scope.allow = Some(kept),
                "deny" => scope.deny = kept,
                _ => return Err(invalid()),
            }
        }
        Ok((scope, written.into()))
    }

    fn allows(&self, name: &str) -> bool {
        let names = |selector: &String| {
            selector
                .strip_prefix("native:")
                .is_some_and(|selected| selected == "*" || selected == name)
        };
        valid_name(name)
            && self
                .allow
                .as_ref()
                .is_none_or(|allow| allow.iter().any(names))
            && !self.deny.iter().any(names)
    }

    fn allows_builtin_mcp(&self) -> bool {
        let has = |list: &[String], wanted: &str| list.iter().any(|selector| selector == wanted);
        if has(&self.deny, "native:*") {
            return false;
        }
        let Some(allow) = &self.allow else {
            return true;
        };
        has(allow, "native:*")
            || RESOURCE_TOOLS.iter().any(|name| self.allows(name))
            || allow.iter().any(|selector| {
                selector
                    .strip_prefix("native:")
                    .is_some_and(|name| name.starts_with("mcp__") && self.allows(name))
            })
    }

    fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if !self.allows_builtin_mcp() {
            args.push("--no-mcp".to_owned());
        }
        let mut excluded: Vec<&str> = NATIVE_TOOLS
            .iter()
            .chain(&RESOURCE_TOOLS)
            .copied()
            .filter(|name| !self.allows(name))
            .collect();
        for name in self
            .deny
            .iter()
            .filter_map(|selector| selector.strip_prefix("native:"))
        {
            if name != "*" && !name.contains(',') && !excluded.contains(&name) {
                excluded.push(name);
            }
        }
        if !excluded.is_empty() {
            args.extend(["--exclude-tools".to_owned(), excluded.join(",")]);
        }
        args
    }
}

/// What the extension is given, and the pi flags that go with it.
#[derive(Default)]
pub struct Limits {
    pub args: Vec<String>,
    pub config: Map<String, Value>,
    /// The scope the extension's receipt must repeat; `None` when the person limits nothing.
    pub receipt: Option<Value>,
}

fn protected_paths(data: &Path) -> Vec<String> {
    let absolute =
        ["runtime/guardrails", "bots.json", "providers/freehand"].map(|name| data.join(name));
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let under_home = absolute.iter().filter_map(|path| {
        let rest = path.strip_prefix(home.as_deref()?).ok()?;
        Some(format!("~/{}", rest.to_string_lossy()))
    });
    let under_home: Vec<String> = under_home.collect();
    let absolute = absolute
        .iter()
        .map(|path| path.to_string_lossy().into_owned());
    absolute.chain(under_home).collect()
}

/// Whether the bot may run programs of its own choice, and so could ask what a program here is asked for it.
pub fn runs_programs(bot: &Value) -> bool {
    let scope = bot.get("toolScope").map(Scope::parse).transpose();
    scope.is_ok_and(|scope| scope.is_none_or(|(scope, _)| scope.allows("bash")))
}

/// `data` must be absolute.
pub fn of(data: &Path, bot: &Value) -> Result<Limits, String> {
    let rules = match bot.get("toolGuardrails") {
        None => None,
        Some(Value::Array(rules)) => Some(rules).filter(|rules| !rules.is_empty()),
        Some(_) => return Err("the bot's tool guardrails are invalid".into()),
    };
    let scope = bot.get("toolScope").map(Scope::parse).transpose()?;
    let mut config = Map::new();
    config.insert("mcpServers".into(), json!({}));
    config.insert("approvalMode".into(), "full".into());
    let asks = scope
        .as_ref()
        .is_none_or(|(scope, _)| scope.allows("ask_user"));
    config.insert("askUser".into(), asks.into());
    let args = scope
        .as_ref()
        .map_or_else(Vec::new, |(scope, _)| scope.args());
    // A receipt is the only proof that the extension loaded and read the rules, and it is written for a scope.
    let receipt = match &scope {
        Some((_, written)) => Some(written.clone()),
        None => rules.map(|_| json!({})),
    };
    if let Some(receipt) = &receipt {
        config.insert("toolScope".into(), receipt.clone());
    }
    if let Some(rules) = rules {
        config.insert("toolGuardrails".into(), rules.clone().into());
        config.insert("protectedPaths".into(), json!(protected_paths(data)));
        config.insert(
            "guardrailLog".into(),
            json!({ "botId": bot["id"], "dir": data.join("guardrail-log").to_string_lossy() }),
        );
    }
    Ok(Limits {
        args,
        config,
        receipt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bot_kept_from_the_shell_runs_no_programs() {
        let runs = |scope: Value| runs_programs(&json!({ "toolScope": scope }));
        assert!(runs_programs(&json!({})));
        assert!(runs(json!({ "deny": ["native:edit"] })));
        assert!(!runs(json!({ "deny": ["native:bash"] })));
        assert!(!runs(json!({ "allow": ["native:read"] })));
        assert!(!runs(json!("broken")));
    }

    #[test]
    fn pi_is_started_and_configured_as_the_node_server_does() {
        let cases: Value = serde_json::from_str(include_str!("limits.vectors.json"))
            .expect("the vectors are JSON");
        for case in cases.as_array().unwrap() {
            let bot = json!({ "id": "b", "toolScope": case["scope"] });
            let limits = of(Path::new("/data"), &bot).unwrap();
            assert_eq!(json!(limits.args), case["args"], "{}", case["scope"]);
            assert_eq!(
                limits.receipt.as_ref(),
                Some(&case["read"]),
                "{}",
                case["scope"]
            );
        }
    }

    #[test]
    fn a_selection_it_cannot_read_runs_no_turn() {
        for scope in [
            json!(null),
            json!([]),
            json!({ "other": [] }),
            json!({ "deny": "native:bash" }),
            json!({ "deny": ["bash"] }),
            json!({ "deny": ["native:"] }),
            json!({ "deny": ["native:a*"] }),
            json!({ "deny": ["mcp:Server:x"] }),
            json!({ "deny": ["mcp:server"] }),
        ] {
            let bot = json!({ "id": "b", "toolScope": scope });
            assert!(of(Path::new("/data"), &bot).is_err(), "{scope}");
        }
        let bot = json!({ "id": "b", "toolGuardrails": {} });
        assert!(of(Path::new("/data"), &bot).is_err());
    }

    #[test]
    fn rules_without_a_selection_still_need_a_receipt() {
        let bot = json!({ "id": "b", "toolGuardrails": [{}] });
        let limits = of(Path::new("/data"), &bot).unwrap();
        assert_eq!(limits.receipt, Some(json!({})));
        assert_eq!(limits.args, Vec::<String>::new());
        assert_eq!(limits.config["protectedPaths"][1], "/data/bots.json");
    }
}
