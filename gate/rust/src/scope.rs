use serde_json::{Map, Value};

use crate::json::utf16_len;

const MAX_SELECTORS: usize = 256;
const MAX_SELECTOR_LENGTH: usize = 1024;
const PHONE_STEP_TOOLS: [&str; 7] = [
    "open_app",
    "tap_text",
    "tap",
    "swipe",
    "type_text",
    "press",
    "read_screen",
];

#[derive(Debug, Default)]
pub struct ToolScope {
    allow: Option<Vec<String>>,
    deny: Option<Vec<String>>,
}

struct Selector<'a> {
    server: Option<&'a str>,
    name: &'a str,
}

pub fn is_server_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && name.len() <= 32
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        })
}

fn has_control(text: &str) -> bool {
    text.chars().any(|ch| ch <= '\u{1f}' || ch == '\u{7f}')
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && utf16_len(name) <= MAX_SELECTOR_LENGTH
        && !has_control(name)
        && !name.contains('*')
}

fn selector(text: &str) -> Option<Selector<'_>> {
    if utf16_len(text) > MAX_SELECTOR_LENGTH || has_control(text) {
        return None;
    }
    if let Some(name) = text.strip_prefix("native:") {
        return (name == "*" || valid_name(name)).then_some(Selector { server: None, name });
    }
    let (server, name) = text.strip_prefix("mcp:")?.split_once(':')?;
    (is_server_name(server) && (name == "*" || valid_name(name))).then_some(Selector {
        server: Some(server),
        name,
    })
}

pub fn parse_tool_scope(value: &Value) -> Option<ToolScope> {
    let mut scope = ToolScope::default();
    for (key, list) in value.as_object()? {
        let list = list.as_array().filter(|list| list.len() <= MAX_SELECTORS)?;
        let mut selectors: Vec<String> = Vec::with_capacity(list.len());
        for entry in list {
            let text = entry.as_str().filter(|text| selector(text).is_some())?;
            if !selectors.iter().any(|seen| seen == text) {
                selectors.push(text.to_owned());
            }
        }
        match key.as_str() {
            "allow" => scope.allow = Some(selectors),
            "deny" => scope.deny = Some(selectors),
            _ => return None,
        }
    }
    Some(scope)
}

fn matches(text: &str, server: &str, names: &[&str]) -> bool {
    selector(text).is_some_and(|selected| {
        selected.server == Some(server) && (selected.name == "*" || names.contains(&selected.name))
    })
}

fn permits_named(scope: &ToolScope, server: &str, names: &[&str]) -> bool {
    scope
        .allow
        .as_ref()
        .is_none_or(|allow| allow.iter().any(|text| matches(text, server, names)))
        && !scope
            .deny
            .as_ref()
            .is_some_and(|deny| deny.iter().any(|text| matches(text, server, names)))
}

struct ActionTool {
    name: &'static str,
    members: &'static [&'static str],
    member: fn(&Map<String, Value>) -> &'static str,
}

fn given(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(_) => true,
    }
}

fn action(args: &Map<String, Value>) -> Option<&str> {
    args.get("action").and_then(Value::as_str)
}

const ACTION_TOOLS: [ActionTool; 8] = [
    ActionTool {
        name: "trigger_info",
        members: &["list_triggers", "list_trigger_events"],
        member: |args| {
            if action(args) == Some("events") {
                "list_trigger_events"
            } else {
                "list_triggers"
            }
        },
    },
    ActionTool {
        name: "trigger",
        members: &["create_trigger", "manage_trigger"],
        member: |args| {
            if action(args) == Some("create") {
                "create_trigger"
            } else {
                "manage_trigger"
            }
        },
    },
    ActionTool {
        name: "delete_trigger",
        members: &["manage_trigger"],
        member: |_| "manage_trigger",
    },
    ActionTool {
        name: "manage_room",
        members: &["manage_room", "create_room"],
        member: |args| {
            if action(args) == Some("create") {
                "create_room"
            } else {
                "manage_room"
            }
        },
    },
    ActionTool {
        name: "session_search",
        members: &["session_search", "session_read"],
        member: |args| {
            if given(args.get("thread_id")) || given(args.get("message_id")) {
                "session_read"
            } else {
                "session_search"
            }
        },
    },
    ActionTool {
        name: "show_widget",
        members: &["show_widget", "update_widget"],
        member: |args| {
            if given(args.get("widget_id")) {
                "update_widget"
            } else {
                "show_widget"
            }
        },
    },
    ActionTool {
        name: "show_html",
        members: &["show_html", "update_html"],
        member: |args| {
            if given(args.get("app_id")) {
                "update_html"
            } else {
                "show_html"
            }
        },
    },
    ActionTool {
        name: "x_search",
        members: &["x_search", "x_user_posts", "x_post", "x_profile"],
        member: |args| match action(args) {
            Some("user_posts") => "x_user_posts",
            Some("post") => "x_post",
            Some("profile") => "x_profile",
            _ => "x_search",
        },
    },
];

struct Alias {
    name: &'static str,
    tools: &'static [&'static str],
    call: fn(&Map<String, Value>) -> (&'static str, &'static str),
}

const ALIASES: [Alias; 11] = [
    Alias {
        name: "list_triggers",
        tools: &["trigger_info"],
        call: |_| ("trigger_info", "list_triggers"),
    },
    Alias {
        name: "list_trigger_events",
        tools: &["trigger_info"],
        call: |_| ("trigger_info", "list_trigger_events"),
    },
    Alias {
        name: "create_trigger",
        tools: &["trigger"],
        call: |_| ("trigger", "create_trigger"),
    },
    Alias {
        name: "manage_trigger",
        tools: &["trigger", "delete_trigger"],
        call: |args| {
            if action(args) == Some("delete") {
                ("delete_trigger", "manage_trigger")
            } else {
                ("trigger", "manage_trigger")
            }
        },
    },
    Alias {
        name: "create_room",
        tools: &["manage_room"],
        call: |_| ("manage_room", "create_room"),
    },
    Alias {
        name: "session_read",
        tools: &["session_search"],
        call: |_| ("session_search", "session_read"),
    },
    Alias {
        name: "update_widget",
        tools: &["show_widget"],
        call: |_| ("show_widget", "update_widget"),
    },
    Alias {
        name: "update_html",
        tools: &["show_html"],
        call: |_| ("show_html", "update_html"),
    },
    Alias {
        name: "x_user_posts",
        tools: &["x_search"],
        call: |_| ("x_search", "x_user_posts"),
    },
    Alias {
        name: "x_post",
        tools: &["x_search"],
        call: |_| ("x_search", "x_post"),
    },
    Alias {
        name: "x_profile",
        tools: &["x_search"],
        call: |_| ("x_search", "x_profile"),
    },
];

fn action_tool(name: &str) -> Option<&'static ActionTool> {
    ACTION_TOOLS.iter().find(|tool| tool.name == name)
}

fn named<'a>(tool: &'a str, member: &'a str) -> Vec<&'a str> {
    if action_tool(tool).is_some_and(|action| action.members.contains(&tool)) {
        vec![member]
    } else {
        vec![tool, member]
    }
}

pub(crate) fn agents_call_identities<'a>(name: &'a str, args: Option<&Value>) -> Vec<Vec<&'a str>> {
    let empty = Map::new();
    let record = args.map(|args| args.as_object().unwrap_or(&empty));
    if let Some(alias) = ALIASES.iter().find(|alias| alias.name == name) {
        return match record {
            None => alias.tools.iter().map(|tool| named(tool, name)).collect(),
            Some(args) => {
                let (tool, member) = (alias.call)(args);
                vec![named(tool, member)]
            }
        };
    }
    let Some(tool) = action_tool(name) else {
        return vec![vec![name]];
    };
    match record {
        None => tool
            .members
            .iter()
            .map(|member| named(name, member))
            .collect(),
        Some(args) => vec![named(name, (tool.member)(args))],
    }
}

pub fn allows_tool(scope: &ToolScope, server: &str, name: &str, args: Option<&Value>) -> bool {
    if !valid_name(name) || !is_server_name(server) {
        return false;
    }
    if server == "phone" && name == "batch" {
        return std::iter::once("batch")
            .chain(PHONE_STEP_TOOLS)
            .all(|step| permits_named(scope, server, &[step]));
    }
    let identities = if server == "agents" {
        agents_call_identities(name, args)
    } else {
        vec![vec![name]]
    };
    identities
        .iter()
        .any(|names| permits_named(scope, server, names))
}
