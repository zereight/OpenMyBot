use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio, exit};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regress::Regex;
use serde_json::{Map, Value, json};

use crate::http::{Client, base64};
use crate::json::{STACK_BYTES, is_js_space, parse, request_key, stringify};
use crate::remote::Address;

type Json = Map<String, Value>;
type Outcome<T> = Result<T, String>;
type EnsureClaim<'a> = &'a (dyn Fn(bool) -> Outcome<()> + Sync);
type Adb<'a> = &'a (dyn Fn(&[&str]) -> Outcome<Vec<u8>> + Sync);
type OnDevice<'a> = &'a (dyn Fn(&str, &[&str]) -> Outcome<Vec<u8>> + Sync);
type Shell<'a> = &'a dyn Fn(&[&str]) -> Outcome<String>;

const CONTROL_WAIT_MS: u64 = 45_000;
const CONTROL_ACT_WITHIN_MS: u128 = 5_000;
pub const CLAIM_TIMEOUT_MS: u64 = CONTROL_WAIT_MS + 10_000;
const ADB_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_ADB_OUTPUT: usize = 16 * 1024 * 1024;
const PHONE_BUSY_TEXT: &str = "Another thread is using the phone. This call was not performed. Pause phone work until that thread finishes, then read the screen again before acting.";
const PHONE_PERSON_TEXT: &str = "A person has taken control of the phone, so this call was NOT performed. Do not act until they hand it back. To wait, call read_screen: each phone call waits up to 45 seconds and returns as soon as they hand the phone back. Meanwhile you may work on anything that does not need the phone.";
const PHONE_HANDED_BACK_TEXT: &str = "The person has handed the phone back. This call was NOT performed: the screen may have changed. Call read_screen, then continue the task.";
const PHONE_WAITED_TEXT: &str = "The phone is free now, but this call had to wait for it, so it was NOT performed. Call again: the next call goes through at once. If you meant to tap or type from an earlier read_screen, call read_screen again first: the screen may have changed while you waited.";
const NO_FIELD_TEXT: &str = "No text field is taking input, so nothing was cleared or typed. Tap the field first, then call type_text again.";
const ADB_KEYBOARD: &str = "com.android.adbkeyboard/.AdbIME";
const KEYCODES: [(&str, &str); 15] = [
    ("back", "KEYCODE_BACK"),
    ("delete", "KEYCODE_DEL"),
    ("down", "KEYCODE_DPAD_DOWN"),
    ("enter", "KEYCODE_ENTER"),
    ("escape", "KEYCODE_BACK"),
    ("home", "KEYCODE_HOME"),
    ("left", "KEYCODE_DPAD_LEFT"),
    ("recent", "KEYCODE_APP_SWITCH"),
    ("return", "KEYCODE_ENTER"),
    ("right", "KEYCODE_DPAD_RIGHT"),
    ("sleep", "KEYCODE_SLEEP"),
    ("space", "KEYCODE_SPACE"),
    ("tab", "KEYCODE_TAB"),
    ("up", "KEYCODE_DPAD_UP"),
    ("wakeup", "KEYCODE_WAKEUP"),
];
const KNOWN_PACKAGES: [(&str, &str); 2] = [
    ("skyscanner", "net.skyscanner.android.main"),
    ("uber", "com.ubercab"),
];
const PHONE_STEP_TOOLS: [&str; 7] = [
    "open_app",
    "tap_text",
    "tap",
    "swipe",
    "type_text",
    "press",
    "read_screen",
];
const STEP_ACTIONS: [&str; 8] = [
    "open_app",
    "tap_text",
    "tap",
    "swipe",
    "type_text",
    "press",
    "read_screen",
    "wait",
];
const MAX_STEPS: usize = 10;
const DEFAULT_WAIT_SECONDS: f64 = 2.0;
const MAX_WAIT_SECONDS: f64 = 60.0;
const DURATION_NEEDS: &str = "duration_ms from 50 to 2000";
const SWIPE_NEEDS: &str =
    "x and y from 0 to 10000, distance from 50 to 10000 and duration_ms from 50 to 2000";
const BATCH_HINT: &str =
    "To do several steps, or to act and then read the screen, in one call, use batch.";
const EARLIER_AND_LATER_STEPS: &str =
    "Steps before it were done; do not repeat them. Later steps were not performed.";

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a fixed pattern compiles")
}

static PACKAGE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+$"));
static COMPONENT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+)\/\S+$"));
static SAFE_TEXT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9 _.,@-]+$"));
static SAFE_KEYBOARD_ID: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[\w.]+\/[\w.]+$"));
static WIRELESS_SERIAL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^adb-[A-Za-z0-9_-]+\._adb-tls-connect\._tcp\.?$"));
static INPUT_VIEW_SHOWN: LazyLock<Regex> = LazyLock::new(|| pattern(r"\bmIsInputViewShown=(\w+)"));
static NO_KEYBOARD_UP: LazyLock<Regex> = LazyLock::new(|| pattern(r"\bmInputShown=false\b"));
static SERVED_CONNECTION: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\bmServedInputConnection(?:Wrapper)?=(\S+)"));
static UI_NODE: LazyLock<Regex> = LazyLock::new(|| pattern(r"<node\s+([^>]+?)\/?\s*>"));
static UI_ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| pattern(r#"([\w:-]+)="([^"]*)""#));
static UI_BOUNDS: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\[(\d+),(\d+)\]\[(\d+),(\d+)\]$"));
static SCREEN_SIZE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(\d+)x(\d+)"));
static CLAIM_NOT_PERFORMED: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r" This call was (?:not|NOT) performed[^.]*\.|, so (?:this call|it) was NOT performed")
});

fn group<'a>(found: &regress::Match, text: &'a str, index: usize) -> &'a str {
    found.group(index).map(|range| &text[range]).unwrap_or("")
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn number_text(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else {
        stringify(&value)
    }
}

fn text_number(text: &str) -> f64 {
    let text = js_trim(text);
    if text.is_empty() {
        return 0.0;
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix)
                .ok()
                .filter(|_| !digits.starts_with('+'))
                .map_or(f64::NAN, |whole| whole as f64);
        }
    }
    if text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        text.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

pub(crate) fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number_text(number.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None | Some(Value::Object(_)) => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => text_number(text),
        Some(array) => text_number(&js_string(Some(array))),
    }
}

fn to_number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(_)) => js_number(value),
        Some(Value::String(text)) if !js_trim(text).is_empty() => text_number(text),
        _ => f64::NAN,
    }
}

fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn given(value: Option<&Value>) -> bool {
    !matches!(value, None | Some(Value::Null)) && value.and_then(Value::as_str) != Some("")
}

fn rounded(value: Option<&Value>) -> f64 {
    js_round(to_number(value))
}

fn absent_or_within(value: Option<&Value>, least: f64, most: f64) -> bool {
    !given(value) || (rounded(value) >= least && rounded(value) <= most)
}

fn duration_ok(args: &Json) -> bool {
    absent_or_within(args.get("duration_ms"), 50.0, 2000.0)
}

fn swipe_fields_ok(args: &Json) -> bool {
    absent_or_within(args.get("x"), 0.0, 10_000.0)
        && absent_or_within(args.get("y"), 0.0, 10_000.0)
        && absent_or_within(args.get("distance"), 50.0, 10_000.0)
        && duration_ok(args)
}

fn is_integer(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Number(number)) if number.as_f64().is_some_and(|n| n.fract() == 0.0))
}

fn env_text(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
}

pub fn resolve_adb_path() -> Option<String> {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let home = env_text("HOME").unwrap_or_default();
    let mut candidates: Vec<String> = Vec::new();
    candidates.extend(env_text("OMB_ADB_PATH"));
    candidates.extend(
        env_text("OMB_RESOURCES_PATH")
            .map(|root| format!("{root}/android-platform-tools/{platform}/adb")),
    );
    candidates.extend(
        std::env::var("PATH")
            .unwrap_or_default()
            .split(':')
            .filter(|entry| !entry.is_empty())
            .map(|entry| format!("{entry}/adb")),
    );
    if platform == "darwin" {
        candidates.push(format!("{home}/Library/Android/sdk/platform-tools/adb"));
        candidates.push("/opt/homebrew/bin/adb".into());
        candidates.push("/usr/local/bin/adb".into());
    }
    if platform == "linux" {
        candidates.push(format!("{home}/Android/Sdk/platform-tools/adb"));
    }
    candidates
        .into_iter()
        .find(|candidate| executable(Path::new(candidate)))
}

fn run_adb(args: &[&str]) -> Outcome<Vec<u8>> {
    let adb = resolve_adb_path().ok_or(
        "Android platform tools are unavailable. Reopen OpenMyBot or install adb.".to_owned(),
    )?;
    let mut child = Command::new(adb)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let pid = child.id() as libc::pid_t;
    let too_much = Arc::new(AtomicBool::new(false));
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let overflow = Arc::clone(&too_much);
    let output = thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        while let Ok(read @ 1..) = stdout.read(&mut chunk) {
            if kept.len() + read > MAX_ADB_OUTPUT {
                overflow.store(true, Ordering::SeqCst);
                unsafe { libc::kill(pid, libc::SIGTERM) };
                break;
            }
            kept.extend_from_slice(&chunk[..read]);
        }
        kept
    });
    let errors = thread::spawn(move || {
        let mut kept = Vec::new();
        let _ = stderr.read_to_end(&mut kept);
        kept
    });
    let deadline = Instant::now() + ADB_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("The Android device command timed out".into());
            }
            Ok(None) => thread::sleep(Duration::from_millis(2)),
            Err(error) => return Err(error.to_string()),
        }
    };
    let output = output.join().unwrap_or_default();
    let errors = errors.join().unwrap_or_default();
    if too_much.load(Ordering::SeqCst) {
        return Err("The Android device returned too much data".into());
    }
    if !status.success() {
        let said = String::from_utf8_lossy(&errors);
        let said = js_trim(&said);
        return Err(if said.is_empty() {
            format!(
                "adb exited {}",
                status.code().map_or("null".into(), |code| code.to_string())
            )
        } else {
            said.to_owned()
        });
    }
    Ok(output)
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    pub state: String,
    pub connection: &'static str,
    pub model: String,
}

pub fn parse_devices(output: &str) -> Vec<Device> {
    let mut devices = Vec::new();
    for raw in output.split('\n') {
        let line = js_trim(raw);
        if line.is_empty()
            || line.starts_with("List of devices attached")
            || line.starts_with("* daemon")
        {
            continue;
        }
        let mut fields = line.split(is_js_space).filter(|field| !field.is_empty());
        let (Some(serial), Some(state)) = (fields.next(), fields.next()) else {
            continue;
        };
        let connection = if serial.starts_with("emulator-") {
            "emulator"
        } else if serial.contains(':') || serial.starts_with("adb-") {
            "network"
        } else {
            "usb"
        };
        let mut properties: HashMap<&str, &str> = HashMap::new();
        for field in fields {
            if let Some(split) = field.find(':').filter(|split| *split > 0) {
                properties.insert(&field[..split], &field[split + 1..]);
            }
        }
        devices.push(Device {
            serial: serial.to_owned(),
            state: state.to_owned(),
            connection,
            model: properties
                .get("model")
                .or(properties.get("product"))
                .copied()
                .unwrap_or("Android device")
                .replace('_', " "),
        });
    }
    devices
}

fn is_phone_transport(device: &Device, selected: Option<&str>) -> bool {
    device.connection == "usb"
        || (device.connection == "network"
            && selected == Some(device.serial.as_str())
            && WIRELESS_SERIAL.find(&device.serial).is_some())
}

/// What this computer gives the phone tools: whether adb was found, and the paired wireless phone PH_ANDROID_SERIAL names.
pub struct Host {
    pub adb_found: bool,
    pub selected: Option<String>,
}

impl Host {
    pub fn from_env() -> Self {
        Host {
            adb_found: resolve_adb_path().is_some(),
            selected: env_text("PH_ANDROID_SERIAL"),
        }
    }
}

fn connected_phones(host: &Host, adb: Adb) -> Outcome<Vec<Device>> {
    if !host.adb_found {
        return Ok(Vec::new());
    }
    Ok(parse_devices(&text(adb(&["devices", "-l"])?))
        .into_iter()
        .filter(|device| is_phone_transport(device, host.selected.as_deref()))
        .collect())
}

fn ready_serial(host: &Host, adb: Adb, requested: Option<&Value>) -> Outcome<String> {
    let devices = connected_phones(host, adb)?;
    let serial = requested
        .and_then(Value::as_str)
        .filter(|serial| !serial.is_empty())
        .map(str::to_owned)
        .or_else(|| host.selected.clone());
    let candidates: Vec<&Device> = devices
        .iter()
        .filter(|device| {
            serial
                .as_ref()
                .is_none_or(|serial| &device.serial == serial)
        })
        .collect();
    let Some(device) = candidates.first() else {
        return Err(if serial.is_some() {
            "The selected Android phone is not connected or allowed"
        } else {
            "No physical USB Android device is connected"
        }
        .into());
    };
    if candidates.len() > 1 && serial.is_none() {
        return Err("Multiple Android devices are connected; pass serial".into());
    }
    if device.state == "unauthorized" {
        return Err("Unlock the phone and accept Allow USB debugging".into());
    }
    if device.state != "device" {
        return Err(format!("The Android device is {}", device.state));
    }
    Ok(device.serial.clone())
}

fn adb_keyboard_shown(input_state: &str) -> bool {
    let own = input_state
        .split("Input method service state for com.android.adbkeyboard.AdbIME@")
        .nth(1)
        .and_then(|rest| rest.split("Input method service state for ").next())
        .unwrap_or("");
    INPUT_VIEW_SHOWN
        .find(own)
        .is_some_and(|found| group(&found, own, 1) == "true")
}

fn no_keyboard_up(input_state: &str) -> bool {
    NO_KEYBOARD_UP.find(input_state).is_some()
}

fn wait_for_input_state(shell: Shell, ready: fn(&str) -> bool) -> Outcome<()> {
    let mut read = 1;
    while !ready(&shell(&["dumpsys", "input_method"])?) {
        if read == 10 {
            return Err(NO_FIELD_TEXT.into());
        }
        thread::sleep(Duration::from_millis(200));
        read += 1;
    }
    Ok(())
}

pub fn type_phone_text(shell: Shell, text: &str, clear: bool, unclaimed: Shell) -> Outcome<String> {
    if text.is_empty() || text.chars().count() > 256 {
        return Err("Android text must be 1 to 256 characters".into());
    }
    if !clear && SAFE_TEXT.find(text).is_some() {
        shell(&["input", "text", &text.replace(' ', "%s")])?;
        return Ok("Typed text into the focused Android field".into());
    }
    let keyboard = shell(&["settings", "get", "secure", "default_input_method"])?;
    let keyboard = js_trim(&keyboard);
    if keyboard == ADB_KEYBOARD {
        return send_through_adb_keyboard(shell, text, clear);
    }
    let listed = shell(&["ime", "list", "-s"])?;
    let switched_on: Vec<&str> = listed.split(is_js_space).collect();
    if !switched_on.contains(&ADB_KEYBOARD)
        || !switched_on.contains(&keyboard)
        || SAFE_KEYBOARD_ID.find(keyboard).is_none()
    {
        return Err(if clear {
            "A field can be cleared only when ADBKeyBoard (https://github.com/senzhk/ADBKeyBoard) is installed and switched on in the phone's keyboard list. Ask the person to set it up, or call type_text without clear and remove the old text with press delete."
        } else {
            "Only letters, digits, spaces and _.,@- can be typed until ADBKeyBoard (https://github.com/senzhk/ADBKeyBoard) is installed and switched on in the phone's keyboard list. Ask the person to set it up, or type only those characters."
        }
        .into());
    }
    wait_for_input_state(shell, |input_state| !no_keyboard_up(input_state))?;
    let sent = shell(&["ime", "set", ADB_KEYBOARD])
        .and_then(|_| wait_for_input_state(shell, adb_keyboard_shown))
        .and_then(|()| send_through_adb_keyboard(shell, text, clear));
    if unclaimed(&["ime", "set", keyboard]).is_err() {
        return Err("The phone is still on ADBKeyBoard, which shows no keys. Tell the person to choose their keyboard again in the phone's settings, and call read_screen to see whether the text arrived.".into());
    }
    sent
}

fn send_through_adb_keyboard(shell: Shell, text: &str, clear: bool) -> Outcome<String> {
    let to_keyboard = |action: &str, extras: &[&str]| {
        let mut command = vec![
            "am",
            "broadcast",
            "-a",
            action,
            "-p",
            "com.android.adbkeyboard",
        ];
        command.extend(extras);
        shell(&command)
    };
    if clear {
        let input_state = shell(&["dumpsys", "input_method"])?;
        if SERVED_CONNECTION
            .find(&input_state)
            .is_some_and(|found| group(&found, &input_state, 1) == "null")
        {
            return Err(NO_FIELD_TEXT.into());
        }
        to_keyboard("ADB_CLEAR_TEXT", &[])?;
    }
    to_keyboard("ADB_INPUT_B64", &["--es", "msg", &base64(text.as_bytes())])?;
    Ok(if clear {
        "Asked ADBKeyBoard to clear the field and sent the text. Use read_screen to check that the field holds only this text."
    } else {
        "Sent the text to ADBKeyBoard. Use read_screen to check that it reached the field."
    }
    .into())
}

fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        .collect()
}

pub fn parse_launchable_packages(output: &str) -> Vec<String> {
    let mut packages: Vec<String> = Vec::new();
    for raw in output.split('\n') {
        let line = js_trim(raw);
        if let Some(found) = COMPONENT.find(line) {
            let package = group(&found, line, 1);
            if !packages.iter().any(|known| known == package) {
                packages.push(package.to_owned());
            }
        }
    }
    packages
}

pub fn find_packages(name: &str, packages: &[String]) -> Vec<String> {
    let installed = |wanted: &str| packages.iter().any(|package| package == wanted);
    if PACKAGE.find(name).is_some() && installed(name) {
        return vec![name.to_owned()];
    }
    let needle = normalize(name);
    if let Some((_, known)) = KNOWN_PACKAGES.iter().find(|(label, _)| *label == needle)
        && installed(known)
    {
        return vec![(*known).to_owned()];
    }
    if needle.len() < 4 {
        return Vec::new();
    }
    let ranked: [fn(&str, &str) -> bool; 3] = [
        |token, needle| token == needle,
        |token, needle| token.starts_with(needle),
        |token, needle| token.contains(needle),
    ];
    for matches in ranked {
        let found: Vec<String> = packages
            .iter()
            .filter(|package| {
                package
                    .split('.')
                    .any(|token| matches(&normalize(token), &needle))
            })
            .cloned()
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

pub fn launch_target(name: &str, packages: &[String]) -> Outcome<String> {
    let mut matches = find_packages(name, packages);
    if matches.len() == 1 {
        return Ok(matches.remove(0));
    }
    Err(if matches.is_empty() {
        format!(
            "No installed launchable app matches {}. open_app knows English names and package names; call list_apps without a query and pass the package name.",
            stringify(name)
        )
    } else {
        format!("App name is ambiguous: {}", matches.join(", "))
    })
}

fn launchable_packages(on_device: OnDevice, serial: &str) -> Outcome<Vec<String>> {
    let output = on_device(
        serial,
        &[
            "shell",
            "cmd",
            "package",
            "query-activities",
            "--brief",
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.LAUNCHER",
        ],
    )?;
    Ok(parse_launchable_packages(&text(output)))
}

fn decode_xml(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[derive(Clone, Debug, PartialEq)]
pub struct UiNode {
    pub text: String,
    pub description: String,
    pub id: String,
    pub class_name: String,
    pub bounds: [f64; 4],
}

pub fn parse_ui_nodes(xml: &str) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    for node in UI_NODE.find_iter(xml) {
        let inner = group(&node, xml, 1);
        let mut attributes: HashMap<&str, String> = HashMap::new();
        for attribute in UI_ATTRIBUTE.find_iter(inner) {
            attributes.insert(
                group(&attribute, inner, 1),
                decode_xml(group(&attribute, inner, 2)),
            );
        }
        let get = |name: &str| attributes.get(name).cloned().unwrap_or_default();
        let bounds_text = get("bounds");
        let Some(bounds) = UI_BOUNDS.find(&bounds_text) else {
            continue;
        };
        let (text, description, id) = (get("text"), get("content-desc"), get("resource-id"));
        if text.is_empty() && description.is_empty() && id.is_empty() {
            continue;
        }
        nodes.push(UiNode {
            text,
            description,
            id,
            class_name: get("class"),
            bounds: [1, 2, 3, 4].map(|index| text_number(group(&bounds, &bounds_text, index))),
        });
    }
    nodes
}

fn read_nodes(on_device: OnDevice, serial: &str) -> Outcome<Vec<UiNode>> {
    let streamed = text(on_device(
        serial,
        &["shell", "uiautomator", "dump", "/dev/tty"],
    )?);
    if let Some(start) = streamed.find("<?xml") {
        return Ok(parse_ui_nodes(&streamed[start..]));
    }
    let remote = "/data/local/tmp/openmaus-window.xml";
    let saved = text(on_device(
        serial,
        &[
            "shell",
            &format!(
                "rm -f {remote}; uiautomator dump {remote} >/dev/null && cat {remote}; status=$?; rm -f {remote}; exit $status"
            ),
        ],
    )?);
    Ok(parse_ui_nodes(&saved[saved.find("<?xml").unwrap_or(0)..]))
}

fn label(node: &UiNode) -> String {
    [node.text.as_str(), node.description.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn node_lines(nodes: &[UiNode]) -> String {
    let lines: Vec<String> = nodes
        .iter()
        .take(250)
        .enumerate()
        .map(|(index, node)| {
            let label = label(node);
            format!(
                "{index}: {} bounds={} class={}",
                stringify(if label.is_empty() { &node.id } else { &label }),
                node.bounds.map(number_text).join(","),
                node.class_name
            )
        })
        .collect();
    if lines.is_empty() {
        "No accessible Android UI text is visible.".into()
    } else {
        lines.join("\n")
    }
}

static SINGLE_TOOLS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let keys: Vec<&str> = KEYCODES.iter().map(|(key, _)| *key).collect();
    vec![
        json!({ "name": "status", "description": "Check USB and configured paired wireless Android phones and their authorization before any Android phone task.", "inputSchema": { "type": "object", "properties": {} } }),
        json!({ "name": "read_screen", "description": "Read visible text, accessibility labels, resource ids, and pixel bounds from the connected Android screen. Use it before choosing what to act on. To act and see the result in one call, put the action and read_screen in one batch.", "inputSchema": { "type": "object", "properties": { "serial": { "type": "string" } } } }),
        json!({ "name": "screenshot", "description": "Capture the connected Android screen when accessibility text is insufficient. Returns a PNG image.", "inputSchema": { "type": "object", "properties": { "serial": { "type": "string" } } } }),
        json!({ "name": "list_apps", "description": "List installed launchable Android package names, optionally filtered by a human app name. Prefer open_app first.", "inputSchema": { "type": "object", "properties": { "query": { "type": "string" }, "serial": { "type": "string" } } } }),
        json!({ "name": "open_app", "description": "Open an installed Android app directly by its English name, such as Uber or Skyscanner, or by its package name. Do not scan the app drawer first.", "inputSchema": { "type": "object", "properties": { "name": { "type": "string" }, "serial": { "type": "string" } }, "required": ["name"] } }),
        json!({ "name": "tap_text", "description": "Tap visible Android text or an accessibility label.", "inputSchema": { "type": "object", "properties": { "text": { "type": "string" }, "exact": { "type": "boolean" }, "index": { "type": "integer", "minimum": 0 }, "serial": { "type": "string" } }, "required": ["text"] } }),
        json!({ "name": "tap", "description": "Tap Android screen pixel coordinates obtained from read_screen or screenshot. Add duration_ms to hold the tap; about 1000 is a long press.", "inputSchema": { "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" }, "duration_ms": { "type": "integer" }, "serial": { "type": "string" } }, "required": ["x", "y"] } }),
        json!({ "name": "swipe", "description": "Swipe the Android screen in a direction. By default the finger moves half the screen through the centre in 260 ms. To scroll a list, a pane or a picker wheel by a chosen amount, give x and y (where the finger starts), distance (pixels it moves) and duration_ms (longer is slower).", "inputSchema": { "type": "object", "properties": { "direction": { "type": "string", "enum": ["up", "down", "left", "right"] }, "x": { "type": "number" }, "y": { "type": "number" }, "distance": { "type": "number" }, "duration_ms": { "type": "integer" }, "serial": { "type": "string" } }, "required": ["direction"] } }),
        json!({ "name": "type_text", "description": "Type text into the focused Android field. Letters, digits, spaces and _.,@- always work; other text, such as Chinese, emoji or +, needs the ADBKeyBoard app switched on in the phone's keyboard list. Set clear to true to empty the field first, which also needs ADBKeyBoard. Never enter passwords or payment details. A one-time code only for a sign-in the person asked for, into the app it was sent for.", "inputSchema": { "type": "object", "properties": { "text": { "type": "string", "maxLength": 256 }, "clear": { "type": "boolean" }, "serial": { "type": "string" } }, "required": ["text"] } }),
        json!({ "name": "press", "description": "Press an Android navigation or keyboard key. wakeup turns the screen on and sleep turns it off.", "inputSchema": { "type": "object", "properties": { "key": { "type": "string", "enum": keys }, "serial": { "type": "string" } }, "required": ["key"] } }),
    ]
});

static WAIT_SCHEMA: LazyLock<Value> =
    LazyLock::new(|| json!({ "properties": { "seconds": { "type": "number", "minimum": 0 } } }));

fn step_schema(action: &str) -> &'static Value {
    if action == "wait" {
        return &WAIT_SCHEMA;
    }
    &SINGLE_TOOLS
        .iter()
        .find(|tool| tool["name"] == action)
        .expect("a step action is a tool")["inputSchema"]
}

fn step_fields(action: &str) -> Vec<&'static str> {
    step_schema(action)["properties"]
        .as_object()
        .into_iter()
        .flat_map(|properties| properties.keys())
        .map(String::as_str)
        .filter(|field| *field != "serial")
        .collect()
}

fn field_owners(field: &str) -> Vec<&'static str> {
    STEP_ACTIONS
        .into_iter()
        .filter(|action| step_fields(action).contains(&field))
        .collect()
}

fn field_note(field: &str) -> Option<&'static str> {
    Some(match field {
        "name" => "the app's English name or package name",
        "text" => "the visible text to tap, or the text to type",
        "exact" => "true to match the whole text, not part of it",
        "index" => "which match of the text, from 0",
        "x" => "pixel x from read_screen or screenshot",
        "y" => "pixel y from read_screen or screenshot",
        "direction" => "which way to swipe",
        "distance" => "pixels the finger moves, 50 to 10000, default half the screen",
        "duration_ms" => {
            "milliseconds a tap is held or a swipe takes, 50 to 2000; without it a tap is not held and a swipe takes 260"
        }
        "key" => "the key to press",
        "seconds" => "how long to wait, 0 to 60, default 2",
        _ => return None,
    })
}

fn step_example(action: &str) -> Value {
    match action {
        "open_app" => json!({ "action": "open_app", "name": "Settings" }),
        "tap_text" => json!({ "action": "tap_text", "text": "Search" }),
        "tap" => json!({ "action": "tap", "x": 540, "y": 1200 }),
        "swipe" => json!({ "action": "swipe", "direction": "up" }),
        "type_text" => json!({ "action": "type_text", "text": "iPad mini" }),
        "press" => json!({ "action": "press", "key": "enter" }),
        "read_screen" => json!({ "action": "read_screen" }),
        _ => json!({ "action": "wait", "seconds": 3 }),
    }
}

static STEP_PROPERTIES: LazyLock<Json> = LazyLock::new(|| {
    let mut properties = Json::new();
    properties.insert(
        "action".into(),
        json!({ "type": "string", "enum": STEP_ACTIONS, "description": "What the step does: a phone tool's name, or wait." }),
    );
    for action in STEP_ACTIONS {
        for field in step_fields(action) {
            if properties.contains_key(field) {
                continue;
            }
            let owners = field_owners(field).join(" and ");
            let mut schema = step_schema(action)["properties"][field].clone();
            schema["description"] = Value::String(match field_note(field) {
                Some(note) => format!("{owners}: {note}."),
                None => owners,
            });
            properties.insert(field.into(), schema);
        }
    }
    properties
});

pub static TOOLS: LazyLock<Value> = LazyLock::new(|| {
    let mut tools: Vec<Value> = SINGLE_TOOLS
        .iter()
        .map(|tool| {
            let name = tool["name"].as_str().unwrap_or("");
            let mut tool = tool.clone();
            if name != "read_screen" && PHONE_STEP_TOOLS.contains(&name) {
                tool["description"] = Value::String(format!(
                    "{} {BATCH_HINT}",
                    tool["description"].as_str().unwrap_or("")
                ));
            }
            tool
        })
        .collect();
    tools.push(json!({
        "name": "batch",
        "description": format!("Run up to {MAX_STEPS} phone steps in order in one call. A step is one of open_app, tap_text, tap, swipe, type_text, press, read_screen or wait, with that tool's fields: {{action, ...fields}}. Add read_screen as the last step to see the result; the batch returns the screen only at a read_screen step. A wait step (0 to {MAX_WAIT_SECONDS} s) gives content time to load. It stops at the first failing step. End a batch where the next screen is uncertain, such as after a step that may open a dialog, and read it before acting further. Example: {{\"steps\":[{{\"action\":\"tap_text\",\"text\":\"Search\"}},{{\"action\":\"type_text\",\"text\":\"iPad mini\"}},{{\"action\":\"press\",\"key\":\"enter\"}},{{\"action\":\"wait\",\"seconds\":3}},{{\"action\":\"read_screen\"}}]}}"),
        "inputSchema": {
            "type": "object",
            "properties": {
                "steps": { "type": "array", "maxItems": MAX_STEPS, "items": { "type": "object", "properties": Value::Object(STEP_PROPERTIES.clone()), "required": ["action"] } },
                "serial": { "type": "string" },
            },
            "required": ["steps"],
        },
    }));
    Value::Array(tools)
});

#[derive(Clone, Debug)]
enum Field {
    Number(f64),
    Flag(bool),
    Text(String),
    Nested(Value),
}

impl Field {
    fn value(&self) -> Value {
        match self {
            Field::Number(number) if number.fract() == 0.0 && number.abs() < 9e15 => {
                json!(*number as i64)
            }
            Field::Number(number) => json!(number),
            Field::Flag(flag) => json!(flag),
            Field::Text(text) => json!(text),
            Field::Nested(value) => value.clone(),
        }
    }

    fn string(&self) -> String {
        match self {
            Field::Number(number) => number_text(*number),
            other => js_string(Some(&other.value())),
        }
    }
}

type Step = Vec<(String, Field)>;

fn field<'a>(step: &'a Step, name: &str) -> Option<&'a Field> {
    step.iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

fn field_number(step: &Step, name: &str) -> Option<f64> {
    match field(step, name)? {
        Field::Number(number) => Some(*number),
        _ => None,
    }
}

fn as_args(step: &Step) -> Json {
    step.iter()
        .map(|(key, value)| (key.clone(), value.value()))
        .collect()
}

fn coerce(name: &str, value: &Value) -> Field {
    let schema = &STEP_PROPERTIES[name];
    let plain = || match value {
        Value::Number(_) => Field::Number(js_number(Some(value))),
        Value::Bool(flag) => Field::Flag(*flag),
        other => Field::Text(js_string(Some(other))),
    };
    match schema["type"].as_str() {
        Some("number" | "integer") => Field::Number(to_number(Some(value))),
        Some("boolean") => match value.as_str() {
            Some("true") => Field::Flag(true),
            Some("false") => Field::Flag(false),
            _ => plain(),
        },
        Some("string") if schema.get("enum").is_some() => {
            Field::Text(js_string(Some(value)).to_lowercase())
        }
        Some("string") if value.is_boolean() => plain(),
        Some("string") => Field::Text(js_string(Some(value))),
        _ => plain(),
    }
}

struct Broken {
    needs: String,
    example: Option<Value>,
}

fn broken(needs: impl Into<String>, example: Option<Value>) -> Option<Broken> {
    Some(Broken {
        needs: needs.into(),
        example,
    })
}

fn with(example: Value, extra: Value) -> Value {
    let mut example = example;
    if let (Some(base), Some(extra)) = (example.as_object_mut(), extra.as_object()) {
        base.extend(extra.clone());
    }
    example
}

fn step_rule_broken(action: &str, step: &Step) -> Option<Broken> {
    let args = as_args(step);
    let text = |name: &str| field(step, name).map_or("undefined".into(), Field::string);
    let in_pixels = |name: &str| {
        field_number(step, name).is_some_and(|n| n.is_finite() && (0.0..=10_000.0).contains(&n))
    };
    let within = |name: &str, least: f64, most: f64| match field(step, name) {
        None => true,
        Some(Field::Number(number)) => {
            let rounded = js_round(*number);
            rounded >= least && rounded <= most
        }
        Some(_) => absent_or_within(args.get(name), least, most),
    };
    let duration = || within("duration_ms", 50.0, 2000.0);
    match action {
        "open_app" if js_trim(&text("name")).is_empty() => {
            broken("name, an app's English name or package name", None)
        }
        "tap_text" if js_trim(&text("text")).is_empty() => broken("text that is not blank", None),
        "tap_text"
            if !field(step, "index").is_none_or(
                |index| matches!(index, Field::Number(n) if n.fract() == 0.0 && *n >= 0.0),
            ) =>
        {
            broken(
                "index as a whole number from 0",
                Some(json!({ "action": "tap_text", "text": "Search", "index": 1 })),
            )
        }
        "tap" if !(in_pixels("x") && in_pixels("y")) => broken("x and y from 0 to 10000", None),
        "tap" if !duration() => broken(
            DURATION_NEEDS,
            Some(json!({ "action": "tap", "x": 540, "y": 900, "duration_ms": 1000 })),
        ),
        "swipe"
            if !(within("x", 0.0, 10_000.0)
                && within("y", 0.0, 10_000.0)
                && within("distance", 50.0, 10_000.0)
                && duration()) =>
        {
            broken(
                SWIPE_NEEDS,
                Some(
                    json!({ "action": "swipe", "direction": "up", "x": 300, "y": 1400, "distance": 400, "duration_ms": 800 }),
                ),
            )
        }
        "type_text" if text("text").chars().count() > 256 => {
            broken("text of at most 256 characters", None)
        }
        "wait"
            if !field(step, "seconds").is_none_or(|seconds| match seconds {
                Field::Number(number) => *number >= 0.0,
                other => js_number(Some(&other.value())) >= 0.0,
            }) =>
        {
            broken("seconds as a number from 0 to 60", None)
        }
        _ => None,
    }
}

fn type_rule_broken(action: &str, step: &Step) -> Option<Broken> {
    for name in step_fields(action) {
        let schema = &step_schema(action)["properties"][name];
        let Some(value) = field(step, name) else {
            continue;
        };
        if schema["type"] == "boolean" {
            if !matches!(value, Field::Flag(_)) {
                return broken(
                    format!("{name} as true or false"),
                    Some(with(step_example(action), json!({ name: true }))),
                );
            }
        } else if let Some(choices) = schema["enum"].as_array() {
            if !choices
                .iter()
                .any(|choice| choice.as_str() == Some(&value.string()))
            {
                let choices: Vec<&str> = choices.iter().filter_map(Value::as_str).collect();
                return broken(format!("{name} as one of {}", choices.join(", ")), None);
            }
        } else if schema["type"] == "string" && !matches!(value, Field::Text(_)) {
            return broken(format!("{name} as a string, not true or false"), None);
        }
    }
    None
}

fn refusal(problem: String) -> String {
    format!("{problem}. No step was performed.")
}

fn parse_json(value: &Value) -> Value {
    value
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_else(|| value.clone())
}

pub fn parse_steps(raw: Option<&Value>) -> Outcome<Vec<Json>> {
    let steps = raw.map(parse_json);
    let Some(steps) = steps
        .as_ref()
        .and_then(Value::as_array)
        .filter(|steps| !steps.is_empty())
    else {
        return Err(refusal(format!(
            "steps needs a list of 1 to {MAX_STEPS} steps, e.g. {{\"steps\":[{{\"action\":\"tap_text\",\"text\":\"Search\"}},{{\"action\":\"read_screen\"}}]}}"
        )));
    };
    if steps.len() > MAX_STEPS {
        return Err(refusal(format!(
            "A batch runs at most {MAX_STEPS} steps, not {}; split them into several batches",
            steps.len()
        )));
    }
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| parse_step(&parse_json(step), index + 1))
        .collect()
}

fn parse_step(raw: &Value, n: usize) -> Outcome<Json> {
    let Some(raw) = raw.as_object() else {
        return Err(refusal(format!(
            "Step {n} needs to be an object such as {}",
            stringify(&step_example("tap_text"))
        )));
    };
    let serial = raw.get("serial");
    if given(serial) {
        let named = match serial {
            Some(Value::String(_) | Value::Number(_)) => js_string(serial),
            _ => "<serial>".into(),
        };
        return Err(refusal(format!(
            "Step {n} names a serial, but a batch runs on one phone; set serial once beside steps, e.g. {}",
            stringify(&json!({ "serial": named, "steps": [step_example("read_screen")] }))
        )));
    }
    let mut step: Step = Vec::new();
    for (name, value) in raw {
        if !STEP_PROPERTIES.contains_key(name) || !given(Some(value)) {
            continue;
        }
        step.push((
            name.clone(),
            if value.is_object() || value.is_array() {
                Field::Nested(value.clone())
            } else {
                coerce(name, value)
            },
        ));
    }
    let action = match field(&step, "action") {
        Some(Field::Text(action)) => action.clone(),
        _ => String::new(),
    };
    if action == "screenshot" {
        return Err(refusal(format!(
            "Step {n}: screenshot returns an image and cannot be a batch step; use read_screen, or call screenshot after the batch"
        )));
    }
    if action == "batch" {
        return Err(refusal(format!(
            "Step {n}: a batch cannot be a batch step; put its steps in this list"
        )));
    }
    let Some(action) = STEP_ACTIONS.into_iter().find(|known| *known == action) else {
        return Err(refusal(format!(
            "Step {n} needs an action from {}, e.g. {}",
            STEP_ACTIONS.join(", "),
            stringify(&step_example("tap_text"))
        )));
    };
    let example = stringify(&step_example(action));
    let fields = step_fields(action);
    let foreign = step
        .iter()
        .map(|(name, _)| name.as_str())
        .find(|name| *name != "action" && !fields.contains(name));
    if foreign == Some("seconds") {
        let seconds = field_number(&step, "seconds")
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .map_or(json!(3), |seconds| Field::Number(seconds).value());
        return Err(refusal(format!(
            "Step {n} ({action}) does not take seconds; put a separate {} step after it",
            stringify(&json!({ "action": "wait", "seconds": seconds }))
        )));
    }
    if let Some(foreign) = foreign {
        return Err(refusal(format!(
            "Step {n} ({action}) does not take {foreign}, which belongs to {}; write it like {example}",
            field_owners(foreign).join(" or ")
        )));
    }
    let missing: Vec<&str> = step_schema(action)["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| field(&step, name).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(refusal(format!(
            "Step {n} ({action}) needs {}, e.g. {example}",
            missing.join(" and ")
        )));
    }
    if let Some((nested, _)) = step
        .iter()
        .find(|(_, value)| matches!(value, Field::Nested(_)))
    {
        return Err(refusal(format!(
            "Step {n} ({action}) needs {nested} as a single value, not a list or an object, e.g. {example}"
        )));
    }
    if let Some(broken) =
        step_rule_broken(action, &step).or_else(|| type_rule_broken(action, &step))
    {
        return Err(refusal(format!(
            "Step {n} ({action}) needs {}, e.g. {}",
            broken.needs,
            broken
                .example
                .map_or(example, |example| stringify(&example))
        )));
    }
    Ok(as_args(&step))
}

fn claim_text(status: u16, body: &mut dyn Read) -> &'static str {
    match status {
        409 => PHONE_BUSY_TEXT,
        423 => {
            let mut answer = Vec::new();
            let _ = body.take(1 << 20).read_to_end(&mut answer);
            let reason = serde_json::from_slice::<Value>(&answer)
                .ok()
                .and_then(|answer| answer.get("reason")?.as_str().map(str::to_owned));
            match reason.as_deref() {
                Some("person") => PHONE_PERSON_TEXT,
                Some("handed-back") => PHONE_HANDED_BACK_TEXT,
                _ => {
                    "OpenMyBot could not reserve the phone for this call. This call was not performed; try again, or start a new turn if it keeps failing."
                }
            }
        }
        401 | 403 => "This turn no longer has phone access. Start a new turn to use the phone.",
        _ => {
            "OpenMyBot could not reserve the phone for this call. This call was not performed; try again, or start a new turn if it keeps failing."
        }
    }
}

/// Whether a claim the harness granted after `waited` may still act: past 5 seconds the screen may have changed.
pub fn granted(waited: Duration) -> Outcome<()> {
    if waited.as_millis() > CONTROL_ACT_WITHIN_MS {
        Err(PHONE_WAITED_TEXT.into())
    } else {
        Ok(())
    }
}

/// Asks the harness at `harness` for the phone before a call acts; without a harness or a token every call may act.
pub fn phone_claim(
    harness: Option<&str>,
    token: Option<&str>,
) -> impl Fn(bool) -> Outcome<()> + Send + Sync + use<> {
    let kept = |value: Option<&str>| {
        value
            .map(|value| js_trim(value).to_owned())
            .filter(|value| !value.is_empty())
    };
    let (harness, token) = (kept(harness), kept(token));
    let client = Client::new(None, None);
    move |mid_call| {
        let (Some(harness), Some(token)) = (&harness, &token) else {
            return Ok(());
        };
        let unreachable = "OpenMyBot could not be reached to reserve the phone. This call was not performed; try again.";
        let asked = Instant::now();
        let target = Address::parse(harness)
            .and_then(|base| base.resolve("/api/internal/phone/claim"))
            .ok_or(unreachable)?;
        let headers = [
            (
                "authorization".to_owned(),
                format!("Bearer {token}").into_bytes(),
            ),
            ("content-type".to_owned(), b"application/json".to_vec()),
        ];
        let mut response = client
            .send(
                "POST",
                &target,
                &headers,
                Some(if mid_call { "{\"wait\":false}" } else { "{}" }),
                Some(Duration::from_millis(CLAIM_TIMEOUT_MS)),
            )
            .map_err(|_| unreachable)?;
        if response.ok() {
            return granted(asked.elapsed());
        }
        Err(claim_text(response.status, &mut response.body).into())
    }
}

/// How long a wait step sleeps, and what it says afterwards.
pub fn wait_plan(requested: Option<&Value>) -> (Duration, String) {
    let asked = requested.map(|value| js_number(Some(value)));
    let seconds = asked.unwrap_or(DEFAULT_WAIT_SECONDS).min(MAX_WAIT_SECONDS);
    let said = if asked.is_some_and(|asked| seconds < asked) {
        format!(
            "Waited {} s (a wait is at most {MAX_WAIT_SECONDS} s)",
            number_text(seconds)
        )
    } else {
        format!("Waited {} s", number_text(seconds))
    };
    (Duration::from_secs_f64(seconds.max(0.0)), said)
}

fn mid_batch_claim_reason(message: &str) -> String {
    let cut = match CLAIM_NOT_PERFORMED.find(message) {
        Some(found) => format!("{}{}", &message[..found.start()], &message[found.end()..]),
        None => message.to_owned(),
    };
    cut.strip_suffix('.').unwrap_or(&cut).to_owned()
}

fn text_result(text: &str, is_error: bool) -> Value {
    let mut result = json!({ "content": [{ "type": "text", "text": text }] });
    if is_error {
        result["isError"] = json!(true);
    }
    result
}

pub fn run_steps(
    serial: &str,
    steps: &[Json],
    ensure_claim: EnsureClaim,
    perform: &dyn Fn(&str, &Json) -> Outcome<String>,
) -> Value {
    let mut lines: Vec<String> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let n = index + 1;
        let action = step.get("action").and_then(Value::as_str).unwrap_or("");
        if n > 1
            && let Err(message) = ensure_claim(true)
        {
            lines.push(format!(
                "Stopped before step {n}: {}. {EARLIER_AND_LATER_STEPS}",
                mid_batch_claim_reason(&message)
            ));
            return text_result(&lines.join("\n"), false);
        }
        let output = if action == "wait" {
            let (pause, said) = wait_plan(step.get("seconds"));
            thread::sleep(pause);
            Ok(said)
        } else {
            perform(serial, step)
        };
        match output {
            Ok(output) if action == "read_screen" => {
                lines.push(format!("{n}. read_screen:\n{output}"))
            }
            Ok(output) => lines.push(format!("{n}. {action}: {output}")),
            Err(problem) => {
                lines.push(format!(
                    "Step {n} failed: {}. Its effect is unknown; call read_screen or screenshot before trying it again. {EARLIER_AND_LATER_STEPS}",
                    mid_batch_claim_reason(&problem)
                ));
                return text_result(&lines.join("\n"), n == 1);
            }
        }
    }
    text_result(&lines.join("\n"), false)
}

fn call_tool(
    host: &Host,
    name: &str,
    args: &Json,
    adb: Adb,
    on_device: OnDevice,
    ensure_claim: EnsureClaim,
) -> Outcome<Value> {
    if name == "status" {
        let available = host.adb_found;
        let devices: Vec<Value> = connected_phones(host, adb)?
            .into_iter()
            .map(|device| json!({ "serial": device.serial, "state": device.state, "connection": device.connection, "model": device.model }))
            .collect();
        let report = json!({ "available": available, "devices": devices });
        return Ok(text_result(
            &serde_json::to_string_pretty(&report).unwrap_or_default(),
            false,
        ));
    }
    let unclaimed = |serial: &str, command: &[&str]| adb(&[&["-s", serial], command].concat());
    if name == "batch" {
        let steps = parse_steps(args.get("steps"))?;
        let serial = ready_serial(host, adb, args.get("serial"))?;
        let perform = |serial: &str, step: &Json| {
            let action = step.get("action").and_then(Value::as_str).unwrap_or("");
            let mut fields = step.clone();
            fields.shift_remove("action");
            let result = call_tool_on(on_device, &unclaimed, serial, action, &fields)?;
            Ok(result["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_owned())
        };
        return Ok(run_steps(&serial, &steps, ensure_claim, &perform));
    }
    let serial = ready_serial(host, adb, args.get("serial"))?;
    call_tool_on(on_device, &unclaimed, &serial, name, args)
}

fn pixel(value: f64) -> String {
    number_text(js_round(value))
}

fn call_tool_on(
    on_device: OnDevice,
    unclaimed: OnDevice,
    serial: &str,
    name: &str,
    args: &Json,
) -> Outcome<Value> {
    let arg_text = |name: &str| match args.get(name) {
        None | Some(Value::Null) => String::new(),
        value => js_string(value),
    };
    match name {
        "read_screen" => Ok(text_result(
            &node_lines(&read_nodes(on_device, serial)?),
            false,
        )),
        "screenshot" => {
            let png = on_device(serial, &["exec-out", "screencap", "-p"])?;
            if !png.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
                return Err("Android returned an invalid screenshot".into());
            }
            Ok(json!({ "content": [
                { "type": "text", "text": format!("Android screenshot from {serial}") },
                { "type": "image", "data": base64(&png), "mimeType": "image/png" },
            ] }))
        }
        "list_apps" => {
            let packages = launchable_packages(on_device, serial)?;
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let listed = if query.is_empty() {
                packages
            } else {
                find_packages(query, &packages)
            };
            Ok(text_result(
                if listed.is_empty() {
                    "No matching launchable app found".into()
                } else {
                    listed.join("\n")
                }
                .as_str(),
                false,
            ))
        }
        "open_app" => {
            let app = arg_text("name");
            let app = js_trim(&app);
            if app.is_empty() {
                return Err("name is required".into());
            }
            let target = launch_target(app, &launchable_packages(on_device, serial)?)?;
            on_device(
                serial,
                &[
                    "shell",
                    "monkey",
                    "-p",
                    &target,
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "1",
                ],
            )?;
            Ok(text_result(&format!("Opened {app} ({target})"), false))
        }
        "tap_text" => {
            let query = js_trim(&arg_text("text")).to_lowercase();
            if query.is_empty() {
                return Err("text is required".into());
            }
            let exact = args.get("exact") == Some(&Value::Bool(true));
            let nodes = read_nodes(on_device, serial)?;
            let mut hits = nodes.iter().filter(|node| {
                [&node.text, &node.description]
                    .into_iter()
                    .filter(|value| !value.is_empty())
                    .map(|value| value.to_lowercase())
                    .any(|label| {
                        if exact {
                            label == query
                        } else {
                            label.contains(&query)
                        }
                    })
            });
            let index = if is_integer(args.get("index")) {
                js_number(args.get("index"))
            } else {
                0.0
            };
            let Some(hit) = (index >= 0.0).then(|| hits.nth(index as usize)).flatten() else {
                return Err(format!(
                    "No visible Android text matches {}",
                    args.get("text").map_or("undefined".into(), stringify)
                ));
            };
            let [x1, y1, x2, y2] = hit.bounds;
            on_device(
                serial,
                &[
                    "shell",
                    "input",
                    "tap",
                    &pixel((x1 + x2) / 2.0),
                    &pixel((y1 + y2) / 2.0),
                ],
            )?;
            Ok(text_result(
                &format!(
                    "Tapped {}",
                    stringify(if hit.text.is_empty() {
                        &hit.description
                    } else {
                        &hit.text
                    })
                ),
                false,
            ))
        }
        "tap" => {
            let (x, y) = (js_number(args.get("x")), js_number(args.get("y")));
            if !x.is_finite()
                || !y.is_finite()
                || x < 0.0
                || y < 0.0
                || x > 10_000.0
                || y > 10_000.0
            {
                return Err("Invalid Android coordinates".into());
            }
            if !duration_ok(args) {
                return Err(format!(
                    "tap needs {DURATION_NEEDS}, e.g. {{\"x\":540,\"y\":900,\"duration_ms\":1000}}"
                ));
            }
            let (x, y) = (pixel(x), pixel(y));
            if given(args.get("duration_ms")) {
                let held = number_text(rounded(args.get("duration_ms")));
                on_device(serial, &["shell", "input", "swipe", &x, &y, &x, &y, &held])?;
                Ok(text_result(
                    &format!("Pressed {x},{y} for {held} ms"),
                    false,
                ))
            } else {
                on_device(serial, &["shell", "input", "tap", &x, &y])?;
                Ok(text_result(&format!("Tapped {x},{y}"), false))
            }
        }
        "swipe" => {
            let direction = arg_text("direction");
            if !swipe_fields_ok(args) {
                return Err(format!(
                    "swipe needs {SWIPE_NEEDS}, e.g. {{\"direction\":\"up\",\"x\":300,\"y\":1400,\"distance\":400,\"duration_ms\":800}}"
                ));
            }
            let size = text(on_device(serial, &["shell", "wm", "size"])?);
            let Some(found) = SCREEN_SIZE.find(&size) else {
                return Err("Could not read Android screen size".into());
            };
            let width = text_number(group(&found, &size, 1));
            let height = text_number(group(&found, &size, 2));
            let (start_x, start_y, dx, dy, reach) = match direction.as_str() {
                "up" => (width / 2.0, height * 0.75, 0.0, -1.0, height / 2.0),
                "down" => (width / 2.0, height * 0.25, 0.0, 1.0, height / 2.0),
                "left" => (width * 0.75, height / 2.0, -1.0, 0.0, width / 2.0),
                "right" => (width * 0.25, height / 2.0, 1.0, 0.0, width / 2.0),
                _ => return Err("Invalid swipe direction".into()),
            };
            let or = |name: &str, fallback: f64| {
                if given(args.get(name)) {
                    rounded(args.get(name))
                } else {
                    fallback
                }
            };
            let (x, y, distance) = (or("x", start_x), or("y", start_y), or("distance", reach));
            let sent = [
                x,
                y,
                x + dx * distance,
                y + dy * distance,
                or("duration_ms", 260.0),
            ]
            .map(pixel);
            let command: Vec<&str> = ["shell", "input", "swipe"]
                .into_iter()
                .chain(sent.iter().map(String::as_str))
                .collect();
            on_device(serial, &command)?;
            let chosen = ["x", "y", "distance", "duration_ms"]
                .into_iter()
                .any(|name| given(args.get(name)));
            Ok(text_result(
                &if chosen {
                    format!(
                        "Swiped from {},{} to {},{} in {} ms",
                        sent[0], sent[1], sent[2], sent[3], sent[4]
                    )
                } else {
                    format!("Swiped {direction}")
                },
                false,
            ))
        }
        "type_text" => {
            let claimed =
                |command: &[&str]| on_device(serial, &[&["shell"], command].concat()).map(text);
            let free =
                |command: &[&str]| unclaimed(serial, &[&["shell"], command].concat()).map(text);
            let typed = match args.get("text") {
                None | Some(Value::Null) => String::new(),
                value => js_string(value),
            };
            Ok(text_result(
                &type_phone_text(
                    &claimed,
                    &typed,
                    args.get("clear") == Some(&Value::Bool(true)),
                    &free,
                )?,
                false,
            ))
        }
        "press" => {
            let key = arg_text("key").to_lowercase();
            let Some((_, code)) = KEYCODES.iter().find(|(known, _)| *known == key) else {
                return Err("Unsupported Android key".into());
            };
            on_device(serial, &["shell", "input", "keyevent", code])?;
            Ok(text_result(&format!("Pressed {key}"), false))
        }
        _ => Err(format!("Unknown phone tool: {name}")),
    }
}

pub fn call_phone_tool(
    host: &Host,
    name: &str,
    args: &Json,
    ensure_claim: EnsureClaim,
    adb: Adb,
) -> Value {
    if let Err(message) = ensure_claim(false) {
        return text_result(&message, true);
    }
    let claimed = |serial: &str, command: &[&str]| {
        ensure_claim(true)?;
        adb(&[&["-s", serial], command].concat())
    };
    call_tool(host, name, args, adb, &claimed, ensure_claim)
        .unwrap_or_else(|problem| text_result(&problem, true))
}

fn send(message: Value) {
    let mut stdout = io::stdout().lock();
    let _ = stdout
        .write_all(format!("{}\n", stringify(&message)).as_bytes())
        .and_then(|()| stdout.flush());
}

fn frame(id: Option<&Value>, key: &str, body: Value) -> Value {
    let mut message = Json::new();
    message.insert("jsonrpc".into(), json!("2.0"));
    if let Some(id) = id {
        message.insert("id".into(), id.clone());
    }
    message.insert(key.into(), body);
    Value::Object(message)
}

pub(crate) fn ok(id: Option<&Value>, result: Value) {
    send(frame(id, "result", result));
}

pub(crate) fn rpc_error(id: Option<&Value>, code: i64, message: String) {
    send(frame(
        id,
        "error",
        json!({ "code": code, "message": message }),
    ));
}

fn note_tools_listed() {
    static NOTED: AtomicBool = AtomicBool::new(false);
    let Some(dir) = env_text("OMB_MCP_CLOCK_DIR") else {
        return;
    };
    if NOTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let path = Path::new(&dir).join(format!("phone.{}.json", std::process::id()));
    if let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
    {
        let _ = file.write_all(stringify(&json!({ "server": "phone", "at": at })).as_bytes());
    }
}

struct Calls {
    cancelled: Mutex<HashMap<Option<String>, bool>>,
    running: Mutex<usize>,
    idle: Condvar,
}

fn handle(
    message: Json,
    calls: &Arc<Calls>,
    ensure_claim: &Arc<dyn Fn(bool) -> Outcome<()> + Send + Sync>,
) {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let empty = Json::new();
    let params = message
        .get("params")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    match method {
        "initialize" => ok(
            id.as_ref(),
            json!({
                "protocolVersion": match params.get("protocolVersion") {
                    None | Some(Value::Null) => "2024-11-05".to_owned(),
                    version => js_string(version),
                },
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "openmausbot-phone", "version": "1" },
            }),
        ),
        "notifications/cancelled" => {
            let key = request_key(params.get("requestId"));
            if let Some(cancelled) = calls
                .cancelled
                .lock()
                .expect("no call panics")
                .get_mut(&key)
            {
                *cancelled = true;
            }
        }
        "notifications/initialized" => {}
        "ping" => ok(id.as_ref(), json!({})),
        "tools/list" => {
            ok(id.as_ref(), json!({ "tools": *TOOLS }));
            note_tools_listed();
        }
        "tools/call" => {
            let name = match params.get("name") {
                None | Some(Value::Null) => String::new(),
                name => js_string(name),
            };
            if !TOOLS
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == name))
            {
                return rpc_error(id.as_ref(), -32602, format!("Unknown tool: {name}"));
            }
            let key = request_key(id.as_ref());
            if name == "batch" {
                calls
                    .cancelled
                    .lock()
                    .expect("no call panics")
                    .insert(key.clone(), false);
            }
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            *calls.running.lock().expect("no call panics") += 1;
            let (calls, ensure_claim) = (Arc::clone(calls), Arc::clone(ensure_claim));
            let work = move || {
                let still_wanted = |mid_call: bool| {
                    let claimed = ensure_claim(mid_call);
                    if calls.cancelled.lock().expect("no call panics").get(&key) == Some(&true) {
                        return Err("The client cancelled this call.".to_owned());
                    }
                    claimed
                };
                let result =
                    call_phone_tool(&Host::from_env(), &name, &args, &still_wanted, &run_adb);
                calls.cancelled.lock().expect("no call panics").remove(&key);
                ok(id.as_ref(), result);
                *calls.running.lock().expect("no call panics") -= 1;
                calls.idle.notify_all();
            };
            let _ = thread::Builder::new().stack_size(8 << 20).spawn(work);
        }
        _ if id.is_some() => rpc_error(id.as_ref(), -32601, format!("Method not found: {method}")),
        _ => {}
    }
}

fn serve() {
    let calls = Arc::new(Calls {
        cancelled: Mutex::new(HashMap::new()),
        running: Mutex::new(0),
        idle: Condvar::new(),
    });
    let ensure_claim: Arc<dyn Fn(bool) -> Outcome<()> + Send + Sync> = Arc::new(phone_claim(
        std::env::var("OMB_HARNESS_URL").ok().as_deref(),
        std::env::var("OMB_PHONE_TOKEN").ok().as_deref(),
    ));
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    while input
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        let text = String::from_utf8_lossy(&line);
        let text = text.strip_suffix('\n').unwrap_or(&text);
        if let Some(Value::Object(message)) = parse(text.strip_suffix('\r').unwrap_or(text)) {
            handle(message, &calls, &ensure_claim);
        }
        line.clear();
    }
    let mut running = calls.running.lock().expect("no call panics");
    while *running > 0 {
        running = calls.idle.wait(running).expect("no call panics");
    }
}

/// The Android phone MCP server on stdio: USB phones, and the one paired wireless phone PH_ANDROID_SERIAL names.
pub fn run() -> ! {
    let server = thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(serve)
        .expect("the phone server starts");
    let _ = server.join();
    exit(0)
}
