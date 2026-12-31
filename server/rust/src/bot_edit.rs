//! What the owner may change about a bot here (server/routes/bot-patch.ts and server/bot-profile.ts). Security: a
//! setting that decides what a bot may do without asking is not among them, so a request that names one is refused
//! whole.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use hyper::StatusCode;
use omb_gate::json::{cut_at, is_js_space, utf16_len};
use regress::Regex;
use serde_json::{Map, Value, json};

use crate::engine;
use crate::held::Held;
use crate::messages::Error;
use crate::sessions::now;
use crate::stored;

const COLORS: [&str; 12] = [
    "green", "blue", "red", "orange", "purple", "cyan", "pink", "yellow", "teal", "coral",
    "silver", "chrome",
];
const CROPS: [&str; 4] = ["mascot", "circle", "rounded", "square"];
const FACES: [&str; 2] = ["white", "black"];
const MATERIALS: [&str; 3] = ["fluffy", "matte", "metallic"];
const SOUL_MAX: usize = 24_000;
const KNOWN: [&str; 33] = [
    "checkWork",
    "name",
    "title",
    "description",
    "soul",
    "notifications",
    "avatarUrl",
    "avatarCrop",
    "avatarZoom",
    "avatarFocusX",
    "avatarFocusY",
    "mascotBody",
    "mascotFaceColor",
    "mascotBodyColor",
    "mascotMaterial",
    "color",
    "mascotExpression",
    "pinned",
    "pinnedInSection",
    "hidden",
    "sidebarHidden",
    "welcomed",
    "section",
    "cwd",
    "browser",
    "browserProfile",
    "computer",
    "modelSelection",
    "threadId",
    "keepThreadModels",
    "requireAvailableModel",
    "memoryUpkeep",
    "toolGuardrails",
];

static BODIES: LazyLock<Vec<String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("bot_bodies.json")).expect("the bodies are JSON")
});
static PICTURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^/api/attachments/[A-Za-z0-9-]+\.(?:png|jpg|gif|webp)$")
        .expect("a fixed pattern compiles")
});
static TINT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^#[0-9a-fA-F]{6}$").expect("a fixed pattern compiles"));

pub fn is_picture(url: &str) -> bool {
    PICTURE.find(url).is_some()
}

/// Members to set, or to drop where the value is `None`.
pub type Patch = Vec<(&'static str, Option<Value>)>;

fn list(words: &[impl AsRef<str>]) -> String {
    let words: Vec<&str> = words.iter().map(AsRef::as_ref).collect();
    let (last, rest) = words.split_last().expect("a list of choices has some");
    format!("{}, or {last}", rest.join(", "))
}

pub fn one_line(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

pub fn text<'a>(
    asked: &'a Map<String, Value>,
    name: &str,
    max: usize,
) -> Result<Option<&'a str>, String> {
    let Some(value) = asked.get(name) else {
        return Ok(None);
    };
    let value = value.as_str().ok_or(format!("{name} must be a string"))?;
    if utf16_len(value) > max {
        return Err(format!("{name} must be at most {max} characters"));
    }
    Ok(Some(value))
}

/// `defaultBotRefusal` in server/default-bot.ts.
pub fn kept_for_good(name: &str) -> String {
    format!(
        "{name} can't be deleted or archived. To take it off the sidebar, choose Hide in its menu, or turn off \"Show {name} in the sidebar\" in Settings → General."
    )
}

/// The parts of a change that need nothing but the request and the folder, checked in the Node server's order.
pub fn read(
    data: &Path,
    sections: &[String],
    record: &Value,
    asked: &Map<String, Value>,
) -> Result<Patch, (StatusCode, String)> {
    if let Some(other) = asked.keys().find(|name| !KNOWN.contains(&name.as_str())) {
        let why = format!("changing a bot's {other} is not ported to omb-server");
        return Err((StatusCode::NOT_IMPLEMENTED, why));
    }
    let mut patch = Patch::new();
    look(asked, &mut patch)
        .and_then(|()| profile(data, asked, &mut patch))
        .map_err(|why| (StatusCode::BAD_REQUEST, why))?;
    let is_default = record.get("defaultBot").is_some();
    if !is_default
        && ["sidebarHidden", "welcomed"]
            .iter()
            .any(|name| asked.contains_key(*name))
    {
        let why = "Only MausBot is hidden this way; archive or delete other bots.";
        return Err((StatusCode::BAD_REQUEST, why.into()));
    }
    if let Some(section) = asked.get("section") {
        section_of(sections, record, section, &mut patch)?;
    }
    if let Some(cwd) = asked.get("cwd") {
        let cwd = folder(cwd).map_err(|why| (StatusCode::BAD_REQUEST, why))?;
        patch.push(("cwd", cwd.map(Value::String)));
    }
    if let Some(raw) = asked.get("toolGuardrails") {
        let input = (!raw.is_null()).then_some(raw);
        let normalized = omb_gate::guardrails::normalize_tool_guardrails(input)
            .map_err(|why| (StatusCode::BAD_REQUEST, why))?;
        if let Some(failures) =
            omb_gate::guardrails::tool_guardrail_example_failures(normalized.as_ref())
                .map_err(|why| (StatusCode::BAD_REQUEST, why))?
        {
            return Err((StatusCode::BAD_REQUEST, failures));
        }
        patch.push(("toolGuardrails", normalized));
    }
    browser(data, asked, &mut patch)?;
    if asked.get("hidden") == Some(&Value::Bool(true)) {
        if is_default {
            let why = kept_for_good(record["name"].as_str().unwrap_or_default());
            return Err((StatusCode::BAD_REQUEST, why));
        }
        if record["chiefOfStaff"] == true {
            let why = "choose another Chief of Staff before hiding this bot";
            return Err((StatusCode::BAD_REQUEST, why.into()));
        }
    }
    Ok(patch)
}

fn look(asked: &Map<String, Value>, patch: &mut Patch) -> Result<(), String> {
    if let Some(color) = asked.get("color") {
        if !COLORS.iter().any(|known| color == known) {
            return Err(format!("color must be {}", list(&COLORS)));
        }
        patch.push(("color", Some(color.clone())));
    }
    if let Some(expression) = asked.get("mascotExpression") {
        let fits = expression
            .as_str()
            .is_some_and(|name| utf16_len(name) <= 80);
        if !(fits || expression.is_null()) {
            return Err(
                "mascotExpression must be null or a state name of at most 80 characters".into(),
            );
        }
        patch.push(("mascotExpression", Some(expression.clone())));
    }
    for name in [
        "pinned",
        "pinnedInSection",
        "hidden",
        "sidebarHidden",
        "welcomed",
        "memoryUpkeep",
    ] {
        if let Some(value) = asked.get(name) {
            if !value.is_boolean() {
                return Err(format!("{name} must be true or false"));
            }
            patch.push((name, Some(value.clone())));
        }
    }
    if let Some(check) = asked.get("checkWork") {
        let fits = check.as_object().is_some_and(|check| {
            let named = check.get("checker").is_none_or(Value::is_string);
            named && check.keys().all(|name| name == "checker")
        });
        if !(fits || check.is_null()) {
            return Err("checkWork must be null or { checker? }, a bot's id".into());
        }
        patch.push(("checkWork", Some(check.clone())));
    }
    if asked.contains_key("pinned") && !asked.contains_key("pinnedInSection") {
        patch.push(("pinnedInSection", Some(false.into())));
    }
    Ok(())
}

fn profile(data: &Path, asked: &Map<String, Value>, patch: &mut Patch) -> Result<(), String> {
    if let Some(name) = text(asked, "name", 100)? {
        if name.trim_matches(is_js_space).is_empty() {
            return Err("name must not be empty".into());
        }
        if !one_line(name) {
            return Err("name must fit on one line".into());
        }
        patch.push(("name", Some(name.into())));
    }
    if let Some(title) = text(asked, "title", 200)? {
        if !one_line(title) {
            return Err("title must fit on one line".into());
        }
        patch.push(("title", Some(title.into())));
    }
    if let Some(description) = text(asked, "description", 4_000)? {
        patch.push(("description", Some(description.into())));
    }
    if let Some(soul) = text(asked, "soul", usize::MAX)? {
        if soul.len() > SOUL_MAX {
            return Err(format!(
                "standing instructions must be at most {SOUL_MAX} bytes"
            ));
        }
        patch.push(("soul", Some(soul.into())));
        patch.push(("soulHash", Some(engine::digest(soul).into())));
        patch.push(("soulDrift", Some(false.into())));
    }
    if let Some(told) = asked.get("notifications") {
        if !told.is_boolean() {
            return Err("notifications must be true or false".into());
        }
        patch.push(("notifications", Some(told.clone())));
    }
    if let Some(picture) = asked.get("avatarUrl") {
        let url = picture.as_str().unwrap_or_default();
        let stored = is_picture(url);
        if !(stored || picture.is_null() || picture == "") {
            let whose = if picture.is_string() {
                ""
            } else {
                "avatarUrl "
            };
            return Err(format!(
                "{whose}must be a stored PNG, JPEG, GIF, or WebP attachment"
            ));
        }
        patch.push(("avatarUrl", stored.then(|| url.into())));
    }
    let choice = |name: &str, known: &[&str], none: bool, why: String| match asked.get(name) {
        None => Ok(None),
        Some(Value::Null) if none => Ok(Some(Value::Null)),
        Some(value) if known.iter().any(|known| value == known) => Ok(Some(value.clone())),
        Some(_) => Err(why),
    };
    let crop = format!("avatarCrop must be {}", list(&CROPS));
    if let Some(crop) = choice("avatarCrop", &CROPS, false, crop)? {
        patch.push(("avatarCrop", Some(crop)));
    }
    for (name, from, to) in [
        ("avatarZoom", 1, 3),
        ("avatarFocusX", 0, 1),
        ("avatarFocusY", 0, 1),
    ] {
        if let Some(value) = asked.get(name) {
            let within = |at: f64| (f64::from(from)..=f64::from(to)).contains(&at);
            if !value.as_f64().is_some_and(within) {
                return Err(format!("{name} must be a number from {from} to {to}"));
            }
            patch.push((name, Some(value.clone())));
        }
    }
    let bodies: Vec<&str> = BODIES.iter().map(String::as_str).collect();
    let body = format!("mascotBody must be {}", list(&bodies));
    if let Some(body) = choice("mascotBody", &bodies, false, body)? {
        patch.push(("mascotBody", Some(body)));
    }
    let face = "mascotFaceColor must be white, black, or null".to_owned();
    if let Some(face) = choice("mascotFaceColor", &FACES, true, face)? {
        patch.push(("mascotFaceColor", Some(face)));
    }
    if let Some(tint) = asked.get("mascotBodyColor") {
        let hex = tint.as_str().filter(|tint| TINT.find(tint).is_some());
        if hex.is_none() && !tint.is_null() {
            return Err("mascotBodyColor must be a #rrggbb hex colour or null".into());
        }
        let tint = hex.map_or(Value::Null, |hex| hex.to_lowercase().into());
        patch.push(("mascotBodyColor", Some(tint)));
    }
    let material = format!("mascotMaterial must be {}, or null", MATERIALS.join(", "));
    if let Some(material) = choice("mascotMaterial", &MATERIALS, true, material)? {
        patch.push(("mascotMaterial", Some(material)));
    }
    if let Some((_, Some(Value::String(url)))) = patch.iter().find(|(name, _)| *name == "avatarUrl")
    {
        let name = url.trim_start_matches("/api/attachments/");
        if !data.join("attachments").join(name).is_file() {
            return Err("avatarUrl must reference an existing stored image".into());
        }
    }
    Ok(())
}

/// Where a bot works on screen: its built-in browser or nowhere, as no computer is ported.
fn browser(
    data: &Path,
    asked: &Map<String, Value>,
    patch: &mut Patch,
) -> Result<(), (StatusCode, String)> {
    let wrong = |why: &str| (StatusCode::BAD_REQUEST, why.to_owned());
    if let Some(on) = asked.get("browser") {
        if !on.is_boolean() {
            return Err(wrong("browser must be true or false"));
        }
        patch.push(("browser", Some(on.clone())));
    }
    if let Some(place) = asked.get("computer") {
        match place.as_str() {
            Some("browser" | "off") => patch.push(("computer", Some(place.clone()))),
            None if place.is_null() => patch.push(("computer", None)),
            _ => {
                let why = "a bot that works on a computer is not ported to omb-server";
                return Err((StatusCode::NOT_IMPLEMENTED, why.into()));
            }
        }
    }
    if let Some(profile) = asked.get("browserProfile") {
        let id = profile.as_str().unwrap_or_default();
        let config = crate::pi_app::config_file(data).unwrap_or_default();
        let mut saved = config["browserProfiles"].as_array().into_iter().flatten();
        if !(profile.is_null() || profile == "")
            && (id.is_empty() || (id != "guest" && !saved.any(|saved| saved["id"] == id)))
        {
            return Err(wrong(
                "browserProfile must name an existing browser profile",
            ));
        }
        patch.push(("browserProfile", (!id.is_empty()).then(|| id.into())));
    }
    Ok(())
}

fn section_of(
    sections: &[String],
    record: &Value,
    asked: &Value,
    patch: &mut Patch,
) -> Result<(), (StatusCode, String)> {
    let wrong = |why: &str| (StatusCode::BAD_REQUEST, why.to_owned());
    let name = match asked {
        Value::Null => "",
        Value::String(name) => name.trim_matches(is_js_space),
        _ => return Err(wrong("section must be a string")),
    };
    if utf16_len(name) > 60 {
        return Err(wrong("section must be at most 60 characters"));
    }
    let before = record["section"].as_str().unwrap_or_default();
    if before.trim_matches(is_js_space) != name {
        // A department sets who its bots may reach and what they are told.
        let why = if record["chiefOfStaff"] == true {
            "moving a Chief of Staff is not ported to omb-server"
        } else if !name.is_empty() && !sections.iter().any(|known| known == name) {
            "making a department is not ported to omb-server"
        } else {
            ""
        };
        if !why.is_empty() {
            return Err((StatusCode::NOT_IMPLEMENTED, why.into()));
        }
    }
    patch.push(("section", (!name.is_empty()).then(|| name.into())));
    Ok(())
}

/// `validateBotCwd` in server/bot-cwd.ts.
fn folder(asked: &Value) -> Result<Option<String>, String> {
    let path = match asked {
        Value::Null => return Ok(None),
        Value::String(path) => path.trim_matches(is_js_space),
        _ => return Err("working folder must be a path".into()),
    };
    if path.is_empty() {
        return Ok(None);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => path.to_owned(),
    };
    if !path.starts_with('/') {
        return Err("working folder must be an absolute path".into());
    }
    let mut folder = PathBuf::from("/");
    for part in Path::new(&path).components() {
        match part {
            Component::Normal(name) => folder.push(name),
            Component::ParentDir => drop(folder.pop()),
            _ => {}
        }
    }
    let shown = folder.to_string_lossy().into_owned();
    match fs::metadata(&folder) {
        Ok(found) if found.is_dir() => Ok(Some(shown)),
        Ok(_) => Err(format!("that path is not a folder: {shown}")),
        Err(_) => Err(format!("that folder doesn't exist: {shown}")),
    }
}

/// The readable copy of the standing instructions (`writeSoulMirror` in server/bot-folder.ts).
pub fn mirror_soul(data: &Path, bot: &str, soul: &str) -> Result<(), Error> {
    engine::private_dir(&data.join("bots").join(bot)).map_err(Error::File)?;
    stored::write(data, &format!("bots/{bot}/SOUL.md"), soul)
}

/// Adds what changed to the bot's history, masked (server/profile-versions.ts).
pub fn record(data: &Path, bot: &str, before: &Value, after: &Value) -> Result<(), String> {
    let folder = data.join("bots").join(bot);
    if !folder.exists() {
        return Ok(());
    }
    let held = Held::read(data)?;
    let mut rows = String::new();
    for field in [
        "name",
        "title",
        "description",
        "soul",
        "cwd",
        "notifications",
    ] {
        let shown = |of: &Value| match &of[field] {
            Value::String(text) => text.clone(),
            Value::Bool(on) => if *on { "on" } else { "off" }.to_owned(),
            _ if field == "notifications" => "on".to_owned(),
            _ => String::new(),
        };
        let (before, after) = (shown(before), shown(after));
        if before == after {
            continue;
        }
        let whole = field == "soul";
        let line = |text: &str| {
            let words: Vec<&str> = text
                .split(is_js_space)
                .filter(|word| !word.is_empty())
                .collect();
            cut_at(&words.join(" "), 200).to_owned()
        };
        let (was, is) = if whole {
            (before, after)
        } else {
            (line(&before), line(&after))
        };
        let summary = if whole {
            format!("soul: {} → {} bytes", was.len(), is.len())
        } else {
            format!("{field}: {} → {}", json!(was), json!(is))
        };
        let restores = whole && held.redact(&was) == was && !was.contains("«redacted ");
        let mut row = json!({
            "id": engine::uuid(),
            "at": now() as u64,
            "actor": "user",
            "via": "api",
            "field": field,
            "summary": held.redact(&summary),
            "before": held.redact(&was),
            "after": held.redact(&is),
            "canRestore": restores,
        });
        if whole && !restores {
            row["restoreUnavailableReason"] = "This version is missing exact text or contains redacted sensitive text and cannot be restored.".into();
        }
        rows.push_str(&format!("{row}\n"));
    }
    if rows.is_empty() {
        return Ok(());
    }
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(folder.join("history.ndjson"))
        .and_then(|mut file| file.write_all(rows.as_bytes()))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(body: Value) -> Result<Patch, (StatusCode, String)> {
        let bot = json!({ "id": "b", "section": "Old" });
        let sections = ["Old".to_owned(), "New".to_owned()];
        read(
            Path::new("/nowhere"),
            &sections,
            &bot,
            body.as_object().unwrap(),
        )
    }

    #[test]
    fn a_change_that_names_what_a_bot_may_do_is_refused_whole() {
        for name in [
            "approvalMode",
            "autoApprove",
            "alwaysAllow",
            "toolScope",
            "toolsOff",
            "connectorScopes",
            "mcpServers",
            "chiefOfStaff",
            "managedSections",
            "visibility",
            "somethingNew",
        ] {
            let refused = asked(json!({ "name": "N", name: null })).unwrap_err();
            assert_eq!(refused.0, StatusCode::NOT_IMPLEMENTED, "{name}");
        }
        let mixed = asked(json!({
            "toolGuardrails": [{ "id": "r", "tools": ["*"], "message": "No." }],
            "toolScope": { "deny": ["native:bash"] }
        }))
        .unwrap_err();
        assert_eq!(mixed.0, StatusCode::NOT_IMPLEMENTED);
        for place in ["cloud", "vm", "local"] {
            let refused = asked(json!({ "computer": place })).unwrap_err();
            assert_eq!(refused.0, StatusCode::NOT_IMPLEMENTED, "{place}");
        }
        let made = asked(json!({ "section": "Brand new" })).unwrap_err();
        assert_eq!(made.0, StatusCode::NOT_IMPLEMENTED);
        assert!(asked(json!({ "section": "New" })).is_ok());
    }

    #[test]
    fn a_bots_browser_is_set_to_what_there_is() {
        let set =
            asked(json!({ "computer": "browser", "browser": true, "browserProfile": "guest" }));
        let set = set.unwrap();
        assert_eq!(set.len(), 3);
        for (own, none) in [
            ("browserProfile", json!(null)),
            ("browserProfile", json!("")),
            ("computer", json!(null)),
        ] {
            assert_eq!(asked(json!({ own: none })).unwrap(), [(own, None)]);
        }
        for wrong in [
            json!({ "browser": "yes" }),
            json!({ "browserProfile": "gone" }),
            json!({ "browserProfile": 5 }),
        ] {
            assert_eq!(
                asked(wrong.clone()).unwrap_err().0,
                StatusCode::BAD_REQUEST,
                "{wrong}"
            );
        }
    }

    #[test]
    fn mausbot_and_a_chief_are_not_hidden() {
        let hidden = json!({ "hidden": true });
        let hide = |bot: Value| {
            let patch = read(Path::new("/"), &[], &bot, hidden.as_object().unwrap());
            patch.map(|_| ()).map_err(|(status, _)| status)
        };
        assert_eq!(hide(json!({ "id": "b" })), Ok(()));
        for bot in [
            json!({ "name": "MausBot", "defaultBot": {} }),
            json!({ "chiefOfStaff": true }),
        ] {
            assert_eq!(hide(bot), Err(StatusCode::BAD_REQUEST));
        }
    }

    #[test]
    fn a_folder_is_named_whole_and_must_be_there() {
        assert_eq!(
            folder(&json!("/usr/../usr/bin/")).unwrap().unwrap(),
            "/usr/bin"
        );
        assert_eq!(folder(&json!("  ")).unwrap(), None);
        for path in [
            json!("usr"),
            json!("/no/such"),
            json!("/etc/hosts"),
            json!(3),
        ] {
            assert!(folder(&path).is_err(), "{path}");
        }
    }

    #[test]
    fn tool_guardrails_are_normalized_and_examples_checked() {
        let added = asked(json!({
            "toolGuardrails": [{
                "id": " no-push ",
                "mode": "enforce",
                "tools": [" native:shell ", "native:shell"],
                "match": { "patterns": ["git push"] },
                "examples": { "deny": ["git push origin main"], "allow": ["git status"] },
                "message": " Use omb-push. "
            }]
        }))
        .unwrap();
        assert_eq!(
            added,
            [(
                "toolGuardrails",
                Some(json!([{
                    "id": "no-push",
                    "tools": ["native:shell"],
                    "match": { "patterns": ["git push"] },
                    "examples": { "deny": ["git push origin main"], "allow": ["git status"] },
                    "message": "Use omb-push."
                }]))
            )]
        );

        for cleared in [json!(null), json!([])] {
            assert_eq!(
                asked(json!({ "toolGuardrails": cleared })).unwrap(),
                [("toolGuardrails", None)]
            );
        }

        for wrong in [
            json!({ "toolGuardrails": {} }),
            json!({ "toolGuardrails": [{ "id": "r", "tools": ["browser"], "message": "No." }] }),
            json!({
                "toolGuardrails": [{
                    "id": "bad-ex",
                    "tools": ["native:shell"],
                    "match": { "patterns": ["git push"] },
                    "examples": { "deny": ["git status"] },
                    "message": "No."
                }]
            }),
            json!({
                "toolGuardrails": [{
                    "id": "bad-log-ex",
                    "mode": "log",
                    "tools": ["native:shell"],
                    "match": { "patterns": ["git push"] },
                    "examples": { "allow": ["git push"] },
                    "message": "No."
                }]
            }),
        ] {
            assert_eq!(
                asked(wrong.clone()).unwrap_err().0,
                StatusCode::BAD_REQUEST,
                "{wrong}"
            );
        }
    }
}
