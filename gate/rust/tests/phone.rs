use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use omb_gate::phone::{
    CLAIM_TIMEOUT_MS, Device, Host, TOOLS, UiNode, call_phone_tool, find_packages, granted,
    launch_target, parse_devices, parse_launchable_packages, parse_steps, parse_ui_nodes,
    phone_claim, run_steps, type_phone_text, wait_plan,
};
use serde_json::{Map, Value, json};

type Outcome<T> = Result<T, String>;
type Commands = Mutex<Vec<Vec<String>>>;

const ADB_KEYBOARD: &str = "com.android.adbkeyboard/.AdbIME";
const VENDOR_KEYBOARD: &str = "com.baidu.input_huawei/.ImeService";
const SENT: &str =
    "Sent the text to ADBKeyBoard. Use read_screen to check that it reached the field.";
const CLEARED_AND_SENT: &str = "Asked ADBKeyBoard to clear the field and sent the text. Use read_screen to check that the field holds only this text.";
const NO_FIELD_TEXT: &str = "No text field is taking input, so nothing was cleared or typed. Tap the field first, then call type_text again.";
const NEEDS_ADB_KEYBOARD: &str = "Only letters, digits, spaces and _.,@- can be typed until ADBKeyBoard (https://github.com/senzhk/ADBKeyBoard) is installed and switched on in the phone's keyboard list. Ask the person to set it up, or type only those characters.";
const STILL_ON_ADB_KEYBOARD: &str = "The phone is still on ADBKeyBoard, which shows no keys. Tell the person to choose their keyboard again in the phone's settings, and call read_screen to see whether the text arrived.";
const PERSON_TEXT: &str = "A person has taken control of the phone, so this call was NOT performed. Do not act until they hand it back. To wait, call read_screen: each phone call waits up to 45 seconds and returns as soon as they hand the phone back. Meanwhile you may work on anything that does not need the phone.";
const PERSON_SAID: &str = "A person has taken control of the phone. Do not act until they hand it back. To wait, call read_screen: each phone call waits up to 45 seconds and returns as soon as they hand the phone back. Meanwhile you may work on anything that does not need the phone";
const HANDED_BACK_TEXT: &str = "The person has handed the phone back. This call was NOT performed: the screen may have changed. Call read_screen, then continue the task.";
const BUSY_TEXT: &str = "Another thread is using the phone. This call was not performed. Pause phone work until that thread finishes, then read the screen again before acting.";
const WAITED_TEXT: &str = "The phone is free now, but this call had to wait for it, so it was NOT performed. Call again: the next call goes through at once. If you meant to tap or type from an earlier read_screen, call read_screen again first: the screen may have changed while you waited.";
const NOT_RESERVED_TEXT: &str = "OpenMyBot could not reserve the phone for this call. This call was not performed; try again, or start a new turn if it keeps failing.";
const ENDED_TURN_TEXT: &str =
    "This turn no longer has phone access. Start a new turn to use the phone.";
const EARLIER_AND_LATER: &str =
    "Steps before it were done; do not repeat them. Later steps were not performed.";
const SCREEN: &str = "0: \"Search\" bounds=0,100,200,180 class=android.widget.TextView";

// Lines cut, in their order, from five `dumpsys input_method` outputs of a Huawei Mate 9 (Android 9). Three are from a switch from the Baidu keyboard to ADBKeyBoard with a search
// field taking input: before `ime set`, right after it (ADBKeyBoard is not bound yet, so the dump has no section for it) and once it shows. The fourth is the home screen with ADBKeyBoard as the keyboard.
// The fifth is 0.3 s after a tap on a search field, with the Baidu keyboard not up yet.
const BEFORE_THE_SWITCH: &str = "  mCurMethodId=com.baidu.input_huawei/.ImeService\n  mCurId=com.baidu.input_huawei/.ImeService mHaveConnect=true mBoundToMethod=true\n  mShowRequested=true mShowExplicitlyRequested=false mShowForced=false mInputShown=true\n  mServedInputConnectionWrapper=ControlledInputConnectionWrapper{connection=com.android.internal.widget.EditableInputConnection@c49480f finished=false mParentInputMethodManager.mActive=true}\nInput method service state for com.baidu.input_huawei.ImeService@ca25e11:\n  mWindowCreated=true mWindowAdded=true\n  mWindowVisible=true mWindowWasVisible=true mInShowWindow=false\n  mExtractedToken=0\n  mIsInputViewShown=true mStatusIcon=0\nLast computed insets:\n";
const SWITCHED_BUT_NOT_BOUND: &str = "  mCurMethodId=com.android.adbkeyboard/.AdbIME\n  mCurId=com.android.adbkeyboard/.AdbIME mHaveConnect=true mBoundToMethod=false\n  mShowRequested=true mShowExplicitlyRequested=false mShowForced=false mInputShown=true\n  mServedInputConnectionWrapper=ControlledInputConnectionWrapper{connection=com.android.internal.widget.EditableInputConnection@9c2709c finished=false mParentInputMethodManager.mActive=true}\n";
const SWITCHED_AND_SHOWN: &str = "  mCurMethodId=com.android.adbkeyboard/.AdbIME\n  mCurId=com.android.adbkeyboard/.AdbIME mHaveConnect=true mBoundToMethod=true\n  mShowRequested=true mShowExplicitlyRequested=false mShowForced=false mInputShown=true\n  mServedInputConnectionWrapper=ControlledInputConnectionWrapper{connection=com.android.internal.widget.EditableInputConnection@9c2709c finished=false mParentInputMethodManager.mActive=true}\nInput method service state for com.android.adbkeyboard.AdbIME@a07f2f1:\n  mWindowCreated=true mWindowAdded=true\n  mWindowVisible=true mWindowWasVisible=true mInShowWindow=false\n  mExtractedToken=0\n  mIsInputViewShown=true mStatusIcon=0\nLast computed insets:\n";
const AFTER_A_TAP: &str = "  mCurMethodId=com.baidu.input_huawei/.ImeService\n  mCurId=com.baidu.input_huawei/.ImeService mHaveConnect=true mBoundToMethod=true\n  mShowRequested=false mShowExplicitlyRequested=false mShowForced=false mInputShown=false\n  mServedInputConnectionWrapper=ControlledInputConnectionWrapper{connection=com.android.internal.widget.EditableInputConnection@bddcaea finished=false mParentInputMethodManager.mActive=true}\nInput method service state for com.baidu.input_huawei.ImeService@31a5ebb:\n  mWindowCreated=true mWindowAdded=true\n  mWindowVisible=true mWindowWasVisible=true mInShowWindow=false\n  mExtractedToken=0\n  mIsInputViewShown=true mStatusIcon=0\nLast computed insets:\n";
const ON_THE_HOME_SCREEN: &str = "  mCurMethodId=com.android.adbkeyboard/.AdbIME\n  mCurId=com.android.adbkeyboard/.AdbIME mHaveConnect=true mBoundToMethod=true\n  mShowRequested=false mShowExplicitlyRequested=false mShowForced=false mInputShown=false\n  mServedInputConnectionWrapper=null\nInput method service state for com.android.adbkeyboard.AdbIME@3f66c6f:\n  mWindowCreated=false mWindowAdded=false\n  mWindowVisible=false mWindowWasVisible=false mInShowWindow=false\n  mExtractedToken=0\n  mIsInputViewShown=false mStatusIcon=0\nLast computed insets:\n";
// From `dumpsys input_method` on a Huawei Mate 9 (Android 9): an app with a text field taking input, and the home screen.
const FIELD: &str = "  mServedConnecting=false\n  mCurrentTextBoxAttribute:\n    inputType=0x90001 imeOptions=0x3 privateImeOptions=null\n    actionLabel=null actionId=0\n  mServedInputConnectionWrapper=ControlledInputConnectionWrapper{connection=com.android.internal.widget.EditableInputConnection@c54836f finished=false mParentInputMethodManager.mActive=true}\n  mCompletions=null\n";
const NO_FIELD: &str = "  mServedConnecting=false\n  mCurrentTextBoxAttribute:\n    inputType=0x0 imeOptions=0x0 privateImeOptions=null\n    actionLabel=null actionId=0\n  mServedInputConnectionWrapper=null\n  mCompletions=null\n";
// Android 13 and later print the same value under this name, followed by its handler.
const NO_FIELD_13: &str = "  mServedInputConnection=null\n  mServedInputConnectionHandler=null\n";

fn words(command: &[&str]) -> Vec<String> {
    command.iter().map(|word| (*word).to_owned()).collect()
}

fn sent(commands: &Commands) -> Vec<Vec<String>> {
    commands.lock().unwrap().clone()
}

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn packages(names: &[&str]) -> Vec<String> {
    words(names)
}

fn usb_host() -> Host {
    Host {
        adb_found: true,
        selected: None,
    }
}

fn tool(name: &str) -> &'static Value {
    TOOLS
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap()
}

fn text_of(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

fn failed(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

fn said(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

#[test]
fn keeps_physical_usb_devices_distinguishable_from_network_and_emulator_transports() {
    let device = |serial: &str, connection: &'static str, model: &str| Device {
        serial: serial.into(),
        state: "device".into(),
        connection,
        model: model.into(),
    };
    assert_eq!(
        parse_devices(
            "List of devices attached\nUSB123 device product:husky model:Pixel_8 usb:1-2 transport_id:4\nemulator-5554 device product:sdk model:Emulator transport_id:6\n192.0.2.4:5555 device product:remote model:Remote transport_id:7\n"
        ),
        vec![
            device("USB123", "usb", "Pixel 8"),
            device("emulator-5554", "emulator", "Emulator"),
            device("192.0.2.4:5555", "network", "Remote"),
        ]
    );
}

#[test]
fn lists_a_paired_wireless_phone_only_when_ph_android_serial_names_it_and_never_another_network_transport()
 {
    let wireless = "adb-EXAMPLE-a1b2c3._adb-tls-connect._tcp";
    let other = "adb-OTHER-123._adb-tls-connect._tcp";
    let plain = "192.0.2.4:5555";
    let calls: Commands = Mutex::new(Vec::new());
    let adb = |args: &[&str]| -> Outcome<Vec<u8>> {
        calls.lock().unwrap().push(words(args));
        Ok([wireless, other, plain, "emulator-5554"]
            .map(|serial| format!("{serial} device model:Pixel"))
            .join("\n")
            .into_bytes())
    };
    let call = |selected: Option<&str>, name: &str, args: Value| {
        let host = Host {
            adb_found: true,
            selected: selected.map(str::to_owned),
        };
        call_phone_tool(&host, name, &object(args), &|_| Ok(()), &adb)
    };
    let status_devices = |selected: Option<&str>| -> Value {
        let status = call(selected, "status", json!({}));
        serde_json::from_str::<Value>(text_of(&status)).unwrap()["devices"].clone()
    };
    assert_eq!(status_devices(None), json!([]));
    assert_eq!(
        status_devices(Some(wireless)),
        json!([{ "serial": wireless, "state": "device", "connection": "network", "model": "Pixel" }])
    );
    for serial in [other, plain, "emulator-5554"] {
        assert_eq!(
            call(Some(wireless), "screenshot", json!({ "serial": serial }))["isError"],
            true
        );
    }
    assert_eq!(status_devices(Some(plain)), json!([]));
    assert!(sent(&calls).iter().all(|args| args[0] == "devices"));
}

#[test]
fn extracts_unique_launchable_packages() {
    assert_eq!(
        parse_launchable_packages(
            "2 activities found:\n      com.ubercab/.presidio.RootActivity\n      net.skyscanner.android.main/net.skyscanner.shell.SplashActivity\n      com.ubercab/.presidio.RootActivity\n    "
        ),
        packages(&["com.ubercab", "net.skyscanner.android.main"])
    );
}

#[test]
fn resolves_common_human_app_names_before_using_package_name_heuristics() {
    let installed = packages(&[
        "com.ubercab",
        "net.skyscanner.android.main",
        "com.example.other",
    ]);
    assert_eq!(
        find_packages("Uber", &installed),
        packages(&["com.ubercab"])
    );
    assert_eq!(
        find_packages("Skyscanner", &installed),
        packages(&["net.skyscanner.android.main"])
    );
}

#[test]
fn tells_the_bot_to_pass_a_package_name_when_no_app_name_matches() {
    let installed = packages(&["com.taobao.idlefish", "com.ubercab"]);
    assert!(
        launch_target("闲鱼", &installed)
            .unwrap_err()
            .contains("call list_apps without a query and pass the package name")
    );
    assert_eq!(
        launch_target("com.taobao.idlefish", &installed).unwrap(),
        "com.taobao.idlefish"
    );
}

#[test]
fn keeps_naming_the_candidates_when_an_app_name_is_ambiguous() {
    assert_eq!(
        launch_target(
            "taobao",
            &packages(&["com.taobao.idlefish", "com.taobao.taobao"])
        )
        .unwrap_err(),
        "App name is ambiguous: com.taobao.idlefish, com.taobao.taobao"
    );
}

#[test]
fn offers_keys_that_turn_the_screen_on_and_off() {
    let keys = tool("press")["inputSchema"]["properties"]["key"]["enum"]
        .as_array()
        .unwrap();
    assert!(keys.contains(&json!("wakeup")) && keys.contains(&json!("sleep")));
}

#[test]
fn turns_android_ui_xml_into_tap_ready_visible_nodes() {
    assert_eq!(
        parse_ui_nodes(
            r#"<?xml version="1.0"?><hierarchy><node text="Where to?" resource-id="com.ubercab:id/input" class="android.widget.TextView" content-desc="Destination" bounds="[12,100][400,180]" /></hierarchy>"#
        ),
        vec![UiNode {
            text: "Where to?".into(),
            description: "Destination".into(),
            id: "com.ubercab:id/input".into(),
            class_name: "android.widget.TextView".into(),
            bounds: [12.0, 100.0, 400.0, 180.0],
        }]
    );
}

/// A phone whose default keyboard is `keyboard`, the only one switched on in its keyboard list.
struct Typing {
    commands: Commands,
    keyboard: String,
    switched_on: Vec<String>,
    dumps: Vec<String>,
    reads: AtomicUsize,
    fails: fn(&[&str]) -> bool,
}

impl Typing {
    fn device(keyboard: &str, input_state: &str) -> Self {
        Typing {
            commands: Mutex::new(Vec::new()),
            keyboard: keyboard.into(),
            switched_on: vec![keyboard.into()],
            dumps: vec![input_state.into()],
            reads: AtomicUsize::new(0),
            fails: |_| false,
        }
    }

    /// A phone whose keyboard list holds `switched_on`, and whose input state reads as each of `dumps` in turn, then as the last of them.
    fn switching(dumps: &[&str], keyboard: &str, switched_on: &[&str]) -> Self {
        Typing {
            switched_on: words(switched_on),
            dumps: words(dumps),
            ..Typing::device(keyboard, "")
        }
    }

    fn failing(self, fails: fn(&[&str]) -> bool) -> Self {
        Typing { fails, ..self }
    }

    fn shell(&self, command: &[&str]) -> Outcome<String> {
        self.commands.lock().unwrap().push(words(command));
        if (self.fails)(command) {
            return Err("error: closed".into());
        }
        Ok(match command {
            ["settings", ..] => format!("{}\n", self.keyboard),
            [_, "list", ..] => format!("{}\n", self.switched_on.join("\n")),
            ["dumpsys", ..] => {
                let read = self.reads.fetch_add(1, Ordering::SeqCst);
                self.dumps[read.min(self.dumps.len() - 1)].clone()
            }
            _ => String::new(),
        })
    }

    fn types(&self, text: &str, clear: bool) -> Outcome<String> {
        let shell = |command: &[&str]| self.shell(command);
        type_phone_text(&shell, text, clear, &shell)
    }

    fn sent(&self) -> Vec<Vec<String>> {
        sent(&self.commands)
    }
}

const KEYBOARD: [&str; 4] = ["settings", "get", "secure", "default_input_method"];
const KEYBOARDS: [&str; 3] = ["ime", "list", "-s"];
const SWITCH: [&str; 3] = ["ime", "set", ADB_KEYBOARD];
const INPUT_STATE: [&str; 2] = ["dumpsys", "input_method"];
const CLEAR: [&str; 6] = [
    "am",
    "broadcast",
    "-a",
    "ADB_CLEAR_TEXT",
    "-p",
    "com.android.adbkeyboard",
];
const RESTORE: [&str; 3] = ["ime", "set", VENDOR_KEYBOARD];

fn input(base64: &str) -> Vec<String> {
    words(&[
        "am",
        "broadcast",
        "-a",
        "ADB_INPUT_B64",
        "-p",
        "com.android.adbkeyboard",
        "--es",
        "msg",
        base64,
    ])
}

fn sequence(parts: &[&[&str]]) -> Vec<Vec<String>> {
    parts.iter().map(|part| words(part)).collect()
}

fn repeated(part: &[&str], times: usize) -> Vec<Vec<String>> {
    vec![words(part); times]
}

#[test]
fn types_basic_ascii_with_android_input_whatever_the_keyboard() {
    for keyboard in [ADB_KEYBOARD, VENDOR_KEYBOARD] {
        let phone = Typing::device(keyboard, FIELD);
        assert_eq!(
            phone.types("iPad mini_6", false).unwrap(),
            "Typed text into the focused Android field"
        );
        assert_eq!(
            phone.sent(),
            sequence(&[&["input", "text", "iPad%smini_6"]])
        );
    }
}

#[test]
fn types_any_other_text_through_adbkeyboard_as_base64_utf8() {
    let phone = Typing::device(ADB_KEYBOARD, FIELD);
    assert_eq!(phone.types("二手 iPad +86 😀", false).unwrap(), SENT);
    assert_eq!(
        phone.sent(),
        [
            sequence(&[&KEYBOARD]),
            vec![input("5LqM5omLIGlQYWQgKzg2IPCfmIA=")]
        ]
        .concat()
    );
}

#[test]
fn types_up_to_256_characters_of_other_text_counting_each_emoji_once() {
    for text in ["二".repeat(256), "😀".repeat(256)] {
        let phone = Typing::device(ADB_KEYBOARD, FIELD);
        assert_eq!(phone.types(&text, false).unwrap(), SENT);
        let firsts: Vec<String> = phone
            .sent()
            .iter()
            .map(|command| command[0].clone())
            .collect();
        assert_eq!(firsts, ["settings", "am"]);
    }
}

#[test]
fn reports_a_failed_adb_command_instead_of_claiming_it_typed() {
    for text in ["iPad", "二手"] {
        let phone = Typing::device(ADB_KEYBOARD, FIELD).failing(|command| command[0] != "settings");
        assert_eq!(phone.types(text, false).unwrap_err(), "error: closed");
    }
}

#[test]
fn asks_for_adbkeyboard_and_types_nothing_when_it_is_not_switched_on_in_the_phones_keyboard_list() {
    let phone = Typing::device(VENDOR_KEYBOARD, FIELD);
    assert_eq!(
        phone.types("二手 iPad", false).unwrap_err(),
        NEEDS_ADB_KEYBOARD
    );
    assert_eq!(phone.sent(), sequence(&[&KEYBOARD, &KEYBOARDS]));
}

#[test]
fn clears_the_field_through_adbkeyboard_then_sends_the_text_the_same_way() {
    for (text, base64) in [
        ("二手 iPad", "5LqM5omLIGlQYWQ="),
        ("iPad mini_6", "aVBhZCBtaW5pXzY="),
    ] {
        let phone = Typing::device(ADB_KEYBOARD, FIELD);
        assert_eq!(phone.types(text, true).unwrap(), CLEARED_AND_SENT);
        assert_eq!(
            phone.sent(),
            [
                sequence(&[&KEYBOARD, &INPUT_STATE, &CLEAR]),
                vec![input(base64)]
            ]
            .concat()
        );
    }
}

#[test]
fn clears_nothing_and_types_nothing_when_no_field_is_taking_input() {
    for dump in [
        NO_FIELD.to_owned(),
        NO_FIELD_13.to_owned(),
        format!("{NO_FIELD}{FIELD}"),
    ] {
        let phone = Typing::device(ADB_KEYBOARD, &dump);
        assert_eq!(phone.types("二手", true).unwrap_err(), NO_FIELD_TEXT);
        assert_eq!(phone.sent(), sequence(&[&KEYBOARD, &INPUT_STATE]));
    }
}

fn fourth_words(phone: &Typing) -> Vec<Option<String>> {
    phone
        .sent()
        .iter()
        .map(|command| command.get(3).cloned())
        .collect()
}

fn cleared_then_typed() -> Vec<Option<String>> {
    vec![
        Some("default_input_method".into()),
        None,
        Some("ADB_CLEAR_TEXT".into()),
        Some("ADB_INPUT_B64".into()),
    ]
}

#[test]
fn goes_by_the_first_app_listed_when_a_second_one_has_no_field() {
    let phone = Typing::device(ADB_KEYBOARD, &format!("{FIELD}{NO_FIELD}"));
    assert!(
        phone
            .types("二手", true)
            .unwrap()
            .contains("Asked ADBKeyBoard to clear the field")
    );
    assert_eq!(fourth_words(&phone), cleared_then_typed());
}

#[test]
fn clears_nothing_and_types_nothing_when_the_input_state_cannot_be_read() {
    let phone = Typing::device(ADB_KEYBOARD, FIELD).failing(|command| command[0] != "settings");
    assert_eq!(phone.types("二手", true).unwrap_err(), "error: closed");
    assert_eq!(phone.sent(), sequence(&[&KEYBOARD, &INPUT_STATE]));
}

#[test]
fn still_clears_on_a_phone_whose_dump_does_not_say() {
    let phone = Typing::device(ADB_KEYBOARD, "");
    assert!(
        phone
            .types("二手", true)
            .unwrap()
            .contains("Asked ADBKeyBoard to clear the field")
    );
    assert_eq!(fourth_words(&phone), cleared_then_typed());
}

#[test]
fn asks_for_adbkeyboard_and_neither_clears_nor_types_when_it_is_not_switched_on_in_the_phones_keyboard_list()
 {
    for text in ["二手 iPad", "iPad"] {
        let phone = Typing::device(VENDOR_KEYBOARD, FIELD);
        let refused = phone.types(text, true).unwrap_err();
        assert!(refused.contains("A field can be cleared only when ADBKeyBoard (https://github.com/senzhk/ADBKeyBoard) is installed and switched on in the phone's keyboard list"));
        assert!(
            refused
                .contains("call type_text without clear and remove the old text with press delete")
        );
        assert_eq!(phone.sent(), sequence(&[&KEYBOARD, &KEYBOARDS]));
    }
}

#[test]
fn sends_no_text_after_a_clear_that_failed() {
    let phone = Typing::device(ADB_KEYBOARD, FIELD)
        .failing(|command| !matches!(command[0], "settings" | "dumpsys"));
    assert_eq!(phone.types("二手", true).unwrap_err(), "error: closed");
    assert_eq!(phone.sent(), sequence(&[&KEYBOARD, &INPUT_STATE, &CLEAR]));
}

#[test]
fn offers_clear_as_an_optional_plain_boolean_beside_the_text() {
    let schema = &tool("type_text")["inputSchema"];
    assert_eq!(schema["properties"]["clear"], json!({ "type": "boolean" }));
    assert_eq!(schema["required"], json!(["text"]));
}

#[test]
fn refuses_empty_or_over_long_text_without_touching_the_phone() {
    for text in [String::new(), "a".repeat(257), "😀".repeat(257)] {
        for clear in [false, true] {
            let phone = Typing::device(ADB_KEYBOARD, FIELD);
            assert_eq!(
                phone.types(&text, clear).unwrap_err(),
                "Android text must be 1 to 256 characters"
            );
            assert!(phone.sent().is_empty());
        }
    }
}

fn switching(dumps: &[&str]) -> Typing {
    Typing::switching(dumps, VENDOR_KEYBOARD, &[VENDOR_KEYBOARD, ADB_KEYBOARD])
}

const OTHER_TEXT_B64: &str = "5LqM5omLIGlQYWQ=";

#[test]
fn switches_to_adbkeyboard_to_type_then_back_to_the_persons_keyboard() {
    for (clear, sends, says) in [
        (false, vec![input(OTHER_TEXT_B64)], SENT),
        (
            true,
            [
                sequence(&[&INPUT_STATE, &CLEAR]),
                vec![input(OTHER_TEXT_B64)],
            ]
            .concat(),
            CLEARED_AND_SENT,
        ),
    ] {
        let phone = switching(&[BEFORE_THE_SWITCH, SWITCHED_AND_SHOWN]);
        assert_eq!(phone.types("二手 iPad", clear).unwrap(), says);
        assert_eq!(
            phone.sent(),
            [
                sequence(&[&KEYBOARD, &KEYBOARDS, &INPUT_STATE, &SWITCH, &INPUT_STATE]),
                sends,
                sequence(&[&RESTORE])
            ]
            .concat()
        );
    }
}

#[test]
fn asks_for_adbkeyboard_and_switches_nothing_when_the_default_keyboard_cannot_be_put_back() {
    let cases: [(&str, &[&str]); 5] = [
        (VENDOR_KEYBOARD, &[VENDOR_KEYBOARD]),
        ("com.example.keys/.Ime", &[VENDOR_KEYBOARD, ADB_KEYBOARD]),
        ("a/b;reboot", &[VENDOR_KEYBOARD, ADB_KEYBOARD]),
        ("com.x/.Ime$Inner", &["com.x/.Ime$Inner", ADB_KEYBOARD]),
        ("com.x$y/.Ime", &["com.x$y/.Ime", ADB_KEYBOARD]),
    ];
    for (keyboard, switched_on) in cases {
        let phone = Typing::switching(&[SWITCHED_AND_SHOWN], keyboard, switched_on);
        assert_eq!(
            phone.types("二手 iPad", false).unwrap_err(),
            NEEDS_ADB_KEYBOARD
        );
        assert_eq!(phone.sent(), sequence(&[&KEYBOARD, &KEYBOARDS]));
    }
}

fn timed(phone: &Typing, clear: bool) -> (Outcome<String>, Duration) {
    let started = Instant::now();
    (phone.types("二手 iPad", clear), started.elapsed())
}

#[test]
fn reads_the_input_state_again_200_ms_later_while_adbkeyboard_is_not_bound_and_types_once_it_shows()
{
    let phone = switching(&[
        BEFORE_THE_SWITCH,
        SWITCHED_BUT_NOT_BOUND,
        SWITCHED_AND_SHOWN,
    ]);
    let (typed, took) = timed(&phone, false);
    assert_eq!(typed.unwrap(), SENT);
    assert!(took >= Duration::from_millis(200) && took < Duration::from_millis(1_500));
    assert_eq!(
        phone.sent(),
        [
            sequence(&[
                &KEYBOARD,
                &KEYBOARDS,
                &INPUT_STATE,
                &SWITCH,
                &INPUT_STATE,
                &INPUT_STATE
            ]),
            vec![input(OTHER_TEXT_B64)],
            sequence(&[&RESTORE])
        ]
        .concat()
    );
}

#[test]
fn switches_only_once_the_tapped_fields_keyboard_is_up_reading_the_input_state_again_200_ms_later()
{
    let phone = switching(&[AFTER_A_TAP, BEFORE_THE_SWITCH, SWITCHED_AND_SHOWN]);
    let (typed, took) = timed(&phone, false);
    assert_eq!(typed.unwrap(), SENT);
    assert!(took >= Duration::from_millis(200) && took < Duration::from_millis(1_500));
    assert_eq!(
        phone.sent(),
        [
            sequence(&[
                &KEYBOARD,
                &KEYBOARDS,
                &INPUT_STATE,
                &INPUT_STATE,
                &SWITCH,
                &INPUT_STATE
            ]),
            vec![input(OTHER_TEXT_B64)],
            sequence(&[&RESTORE])
        ]
        .concat()
    );
}

#[test]
fn neither_clears_types_nor_switches_when_at_the_tenth_read_1_8_s_after_the_first_no_keyboard_is_up()
 {
    let phone = switching(&[AFTER_A_TAP]);
    let (typed, took) = timed(&phone, true);
    assert_eq!(typed.unwrap_err(), NO_FIELD_TEXT);
    assert!(took >= Duration::from_millis(1_800) && took < Duration::from_millis(5_000));
    assert_eq!(
        phone.sent(),
        [
            sequence(&[&KEYBOARD, &KEYBOARDS]),
            repeated(&INPUT_STATE, 10)
        ]
        .concat()
    );
}

#[test]
fn does_not_hold_the_switch_back_on_a_phone_whose_dump_does_not_say_whether_a_keyboard_is_up() {
    let phone = switching(&["", SWITCHED_AND_SHOWN]);
    let (typed, took) = timed(&phone, false);
    assert_eq!(typed.unwrap(), SENT);
    assert!(took < Duration::from_millis(200));
    assert_eq!(
        phone.sent(),
        [
            sequence(&[&KEYBOARD, &KEYBOARDS, &INPUT_STATE, &SWITCH, &INPUT_STATE]),
            vec![input(OTHER_TEXT_B64)],
            sequence(&[&RESTORE])
        ]
        .concat()
    );
}

#[test]
fn still_types_when_adbkeyboard_shows_only_at_the_tenth_read_1_8_s_after_the_first() {
    let dumps = [
        vec![BEFORE_THE_SWITCH],
        vec![SWITCHED_BUT_NOT_BOUND; 9],
        vec![SWITCHED_AND_SHOWN],
    ]
    .concat();
    let phone = switching(&dumps);
    let (typed, took) = timed(&phone, false);
    assert_eq!(typed.unwrap(), SENT);
    assert!(took >= Duration::from_millis(1_800) && took < Duration::from_millis(5_000));
    assert_eq!(
        phone.sent(),
        [
            sequence(&[&KEYBOARD, &KEYBOARDS, &INPUT_STATE, &SWITCH]),
            repeated(&INPUT_STATE, 10),
            vec![input(OTHER_TEXT_B64)],
            sequence(&[&RESTORE])
        ]
        .concat()
    );
}

#[test]
fn types_nothing_and_switches_back_when_at_the_tenth_read_1_8_s_after_the_switch_adbkeyboard_still_does_not_show()
 {
    // The last dump is made up: no phone has printed ADBKeyBoard's section empty with another keyboard's section after it showing.
    let made_up_dump_with_a_later_section = "Input method service state for com.android.adbkeyboard.AdbIME@a:\nInput method service state for com.baidu.input_huawei.ImeService@b:\n  mIsInputViewShown=true\n";
    for dump in [
        SWITCHED_BUT_NOT_BOUND,
        ON_THE_HOME_SCREEN,
        BEFORE_THE_SWITCH,
        made_up_dump_with_a_later_section,
    ] {
        let phone = switching(&[BEFORE_THE_SWITCH, dump]);
        let (typed, took) = timed(&phone, false);
        assert_eq!(typed.unwrap_err(), NO_FIELD_TEXT);
        assert!(took >= Duration::from_millis(1_800) && took < Duration::from_millis(5_000));
        assert_eq!(
            phone.sent(),
            [
                sequence(&[&KEYBOARD, &KEYBOARDS, &INPUT_STATE, &SWITCH]),
                repeated(&INPUT_STATE, 10),
                sequence(&[&RESTORE])
            ]
            .concat()
        );
    }
}

/// A stand-in for the app's claim route: answers each request with the next of `answers`, then the last of them.
struct Harness {
    url: String,
    asked: Arc<Mutex<Vec<(String, String)>>>,
}

fn harness(answers: Vec<(u16, &'static str)>, delay: Duration) -> Harness {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut length, mut authorization, mut line) = (0usize, String::new(), String::new());
            while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if lower.starts_with("authorization:") {
                    authorization = line["authorization:".len()..].trim().to_owned();
                }
                line.clear();
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).unwrap();
            seen.lock()
                .unwrap()
                .push((authorization, String::from_utf8(body).unwrap()));
            thread::sleep(delay);
            let (status, body) = answers[index.min(answers.len() - 1)];
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    Harness { url, asked }
}

fn answering(answers: Vec<(u16, &'static str)>) -> Harness {
    harness(answers, Duration::ZERO)
}

#[test]
fn proceeds_without_a_harness_when_the_server_runs_standalone() {
    let harness = answering(vec![(200, "{}")]);
    assert_eq!(phone_claim(None, None)(false), Ok(()));
    assert_eq!(phone_claim(Some(&harness.url), None)(false), Ok(()));
    assert_eq!(phone_claim(Some(&harness.url), Some("  "))(false), Ok(()));
    assert_eq!(phone_claim(None, Some("tok"))(false), Ok(()));
    assert!(harness.asked.lock().unwrap().is_empty());
}

#[test]
fn claims_lazily_and_revalidates_ownership_on_every_call() {
    let harness = answering(vec![(200, "{}")]);
    let ensure = phone_claim(Some(&harness.url), Some("tok"));
    assert!(harness.asked.lock().unwrap().is_empty());
    assert_eq!(ensure(false), Ok(()));
    assert_eq!(ensure(false), Ok(()));
    let asked = harness.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].0, "Bearer tok");
}

#[test]
fn tells_the_harness_which_claim_comes_from_the_middle_of_a_call() {
    let harness = answering(vec![(200, "{}")]);
    let ensure = phone_claim(Some(&harness.url), Some("tok"));
    let _ = ensure(false);
    let _ = ensure(true);
    let bodies: Vec<String> = harness
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(bodies, ["{}", "{\"wait\":false}"]);
}

#[test]
fn rejects_a_previously_successful_caller_after_ownership_is_lost() {
    for status in [401, 403, 409] {
        let harness = answering(vec![(200, "{}"), (status, "{}")]);
        let ensure = phone_claim(Some(&harness.url), Some("tok"));
        assert_eq!(ensure(false), Ok(()));
        assert!(ensure(false).is_err());
        assert_eq!(harness.asked.lock().unwrap().len(), 2);
    }
}

#[test]
fn returns_the_blocked_text_on_conflict_and_retries_on_a_later_call() {
    let harness = answering(vec![(409, "{}"), (200, "{}")]);
    let ensure = phone_claim(Some(&harness.url), Some("tok"));
    assert_eq!(ensure(false), Err(BUSY_TEXT.into()));
    assert_eq!(ensure(false), Ok(()));
    assert_eq!(harness.asked.lock().unwrap().len(), 2);
}

#[test]
fn names_the_ended_turn_when_the_capability_is_gone_and_stays_honest_on_transport_failure() {
    let harness = answering(vec![(401, "{}")]);
    assert_eq!(
        phone_claim(Some(&harness.url), Some("tok"))(false),
        Err(ENDED_TURN_TEXT.into())
    );
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let nowhere = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    assert!(
        phone_claim(Some(&nowhere), Some("tok"))(false)
            .unwrap_err()
            .contains("could not be reached")
    );
}

#[test]
fn tells_the_bot_what_a_423_means() {
    for (body, message) in [
        ("{\"reason\":\"person\"}", PERSON_TEXT),
        ("{\"reason\":\"handed-back\"}", HANDED_BACK_TEXT),
        ("{}", NOT_RESERVED_TEXT),
    ] {
        let harness = answering(vec![(423, body)]);
        assert_eq!(
            phone_claim(Some(&harness.url), Some("tok"))(false),
            Err(message.into())
        );
    }
}

#[test]
fn gives_the_harness_55_seconds_to_answer_past_its_45_second_wait() {
    assert_eq!(CLAIM_TIMEOUT_MS, 55_000);
}

#[test]
fn acts_on_a_claim_granted_late_only_when_that_is_within_5_seconds() {
    assert_eq!(granted(Duration::from_millis(5_000)), Ok(()));
    assert_eq!(
        granted(Duration::from_millis(5_001)),
        Err(WAITED_TEXT.into())
    );
}

#[test]
fn parses_batch_steps() {
    let ten = json!(vec![json!({ "action": "read_screen" }); 10]);
    let emoji = "😀".repeat(256);
    let cases = [
        (
            "coerces named fields",
            json!([{ "action": "Tap", "x": "540", "y": 1200 }]),
            json!([{ "action": "tap", "x": 540, "y": 1200 }]),
        ),
        (
            "keeps a numeric code a string",
            json!([{ "action": "type_text", "text": "10001" }, { "action": "type_text", "text": 10001 }]),
            json!([{ "action": "type_text", "text": "10001" }, { "action": "type_text", "text": "10001" }]),
        ),
        (
            "coerces a match index and exact",
            json!([{ "action": "tap_text", "text": "Search", "index": "1", "exact": "true" }, { "action": "tap_text", "text": "Search", "exact": "false" }]),
            json!([{ "action": "tap_text", "text": "Search", "index": 1, "exact": true }, { "action": "tap_text", "text": "Search", "exact": false }]),
        ),
        (
            "treats null and empty fields as absent",
            json!([{ "action": "tap_text", "text": "Search", "index": null, "exact": "", "seconds": null }, { "action": "wait", "seconds": "" }]),
            json!([{ "action": "tap_text", "text": "Search" }, { "action": "wait" }]),
        ),
        (
            "lowercases action, key and direction",
            json!([{ "action": "PRESS", "key": "Enter" }, { "action": "swipe", "direction": "UP" }]),
            json!([{ "action": "press", "key": "enter" }, { "action": "swipe", "direction": "up" }]),
        ),
        (
            "ignores fields no action takes",
            json!([{ "action": "read_screen", "verify": true }, { "action": "open_app", "name": "Settings", "why": "check" }]),
            json!([{ "action": "read_screen" }, { "action": "open_app", "name": "Settings" }]),
        ),
        (
            "parses steps given as JSON text",
            json!("[{\"action\":\"read_screen\"}]"),
            json!([{ "action": "read_screen" }]),
        ),
        (
            "parses a step given as JSON text",
            json!(["{\"action\":\"press\",\"key\":\"back\"}"]),
            json!([{ "action": "press", "key": "back" }]),
        ),
        (
            "accepts waits from 0 and above 60",
            json!([{ "action": "wait" }, { "action": "wait", "seconds": 0 }, { "action": "wait", "seconds": "75" }]),
            json!([{ "action": "wait" }, { "action": "wait", "seconds": 0 }, { "action": "wait", "seconds": 75 }]),
        ),
        ("accepts 10 steps", ten.clone(), ten),
        (
            "coerces both coordinates",
            json!([{ "action": "tap", "x": "540", "y": "1200" }]),
            json!([{ "action": "tap", "x": 540, "y": 1200 }]),
        ),
        (
            "counts text to type in characters, as type_text does",
            json!([{ "action": "type_text", "text": emoji }]),
            json!([{ "action": "type_text", "text": emoji }]),
        ),
        (
            "treats a null or empty serial on a step as absent",
            json!([{ "action": "read_screen", "serial": null }, { "action": "read_screen", "serial": "" }]),
            json!([{ "action": "read_screen" }, { "action": "read_screen" }]),
        ),
        (
            "coerces clear on text to type",
            json!([{ "action": "type_text", "text": "x", "clear": true }, { "action": "type_text", "text": "x", "clear": "true" }]),
            json!([{ "action": "type_text", "text": "x", "clear": true }, { "action": "type_text", "text": "x", "clear": true }]),
        ),
        (
            "ignores fields named like an object's built-ins",
            json!(
                "[{\"action\":\"read_screen\",\"constructor\":\"x\",\"toString\":\"y\",\"__proto__\":{\"action\":\"tap\"}}]"
            ),
            json!([{ "action": "read_screen" }]),
        ),
    ];
    for (case, raw, steps) in cases {
        assert_eq!(
            parse_steps(Some(&raw)).map(|steps| json!(steps)),
            Ok(steps),
            "{case}"
        );
    }
}

#[test]
fn refuses_batch_steps() {
    let eleven = json!(vec![json!({ "action": "read_screen" }); 11]);
    let long = "a".repeat(257);
    let no_action = "Step 1 needs an action from open_app, tap_text, tap, swipe, type_text, press, read_screen, wait, e.g. {\"action\":\"tap_text\",\"text\":\"Search\"}. No step was performed.";
    let off_screen = "Step 1 (tap) needs x and y from 0 to 10000, e.g. {\"action\":\"tap\",\"x\":540,\"y\":1200}. No step was performed.";
    let bad_wait = "Step 1 (wait) needs seconds as a number from 0 to 60, e.g. {\"action\":\"wait\",\"seconds\":3}. No step was performed.";
    let bad_index = "Step 1 (tap_text) needs index as a whole number from 0, e.g. {\"action\":\"tap_text\",\"text\":\"Search\",\"index\":1}. No step was performed.";
    let bad_swipe = "Step 1 (swipe) needs x and y from 0 to 10000, distance from 50 to 10000 and duration_ms from 50 to 2000, e.g. {\"action\":\"swipe\",\"direction\":\"up\",\"x\":300,\"y\":1400,\"distance\":400,\"duration_ms\":800}. No step was performed.";
    let bad_hold = "Step 1 (tap) needs duration_ms from 50 to 2000, e.g. {\"action\":\"tap\",\"x\":540,\"y\":900,\"duration_ms\":1000}. No step was performed.";
    let separate_wait_3 = "Step 1 (tap) does not take seconds; put a separate {\"action\":\"wait\",\"seconds\":3} step after it. No step was performed.";
    let no_steps = "steps needs a list of 1 to 10 steps, e.g. {\"steps\":[{\"action\":\"tap_text\",\"text\":\"Search\"},{\"action\":\"read_screen\"}]}. No step was performed.";
    let cases: Vec<(&str, Option<Value>, &str)> = vec![
        (
            "a wait field on another action",
            Some(json!([{ "action": "tap", "x": 1, "y": 2, "seconds": 5 }])),
            "Step 1 (tap) does not take seconds; put a separate {\"action\":\"wait\",\"seconds\":5} step after it. No step was performed.",
        ),
        (
            "a field of another action",
            Some(json!([{ "action": "tap", "x": 1, "y": 2, "text": "Go" }])),
            "Step 1 (tap) does not take text, which belongs to tap_text or type_text; write it like {\"action\":\"tap\",\"x\":540,\"y\":1200}. No step was performed.",
        ),
        (
            "missing fields",
            Some(json!([{ "action": "tap" }])),
            "Step 1 (tap) needs x and y, e.g. {\"action\":\"tap\",\"x\":540,\"y\":1200}. No step was performed.",
        ),
        (
            "a missing field in a later step",
            Some(json!([{ "action": "read_screen" }, { "action": "type_text", "text": "" }])),
            "Step 2 (type_text) needs text, e.g. {\"action\":\"type_text\",\"text\":\"iPad mini\"}. No step was performed.",
        ),
        (
            "a screenshot step",
            Some(json!([{ "action": "screenshot" }])),
            "Step 1: screenshot returns an image and cannot be a batch step; use read_screen, or call screenshot after the batch. No step was performed.",
        ),
        (
            "a batch step",
            Some(json!([{ "action": "batch", "steps": [{ "action": "read_screen" }] }])),
            "Step 1: a batch cannot be a batch step; put its steps in this list. No step was performed.",
        ),
        (
            "an action that is not a step",
            Some(json!([{ "action": "status" }])),
            no_action,
        ),
        (
            "a wait that is not a number",
            Some(json!([{ "action": "wait", "seconds": "x" }])),
            bad_wait,
        ),
        (
            "coordinates off the screen",
            Some(json!([{ "action": "tap", "x": -1, "y": 2 }])),
            off_screen,
        ),
        (
            "a fractional match index",
            Some(json!([{ "action": "tap_text", "text": "Search", "index": "1.5" }])),
            bad_index,
        ),
        (
            "an exact that is not true or false",
            Some(json!([{ "action": "tap_text", "text": "Search", "exact": "yes" }])),
            "Step 1 (tap_text) needs exact as true or false, e.g. {\"action\":\"tap_text\",\"text\":\"Search\",\"exact\":true}. No step was performed.",
        ),
        (
            "blank text to tap",
            Some(json!([{ "action": "tap_text", "text": "  " }])),
            "Step 1 (tap_text) needs text that is not blank, e.g. {\"action\":\"tap_text\",\"text\":\"Search\"}. No step was performed.",
        ),
        (
            "a blank app name",
            Some(json!([{ "action": "open_app", "name": " " }])),
            "Step 1 (open_app) needs name, an app's English name or package name, e.g. {\"action\":\"open_app\",\"name\":\"Settings\"}. No step was performed.",
        ),
        (
            "text too long to type",
            Some(json!([{ "action": "type_text", "text": long }])),
            "Step 1 (type_text) needs text of at most 256 characters, e.g. {\"action\":\"type_text\",\"text\":\"iPad mini\"}. No step was performed.",
        ),
        (
            "an unknown swipe direction",
            Some(json!([{ "action": "swipe", "direction": "north" }])),
            "Step 1 (swipe) needs direction as one of up, down, left, right, e.g. {\"action\":\"swipe\",\"direction\":\"up\"}. No step was performed.",
        ),
        (
            "an unknown key",
            Some(json!([{ "action": "press", "key": "f13" }])),
            "Step 1 (press) needs key as one of back, delete, down, enter, escape, home, left, recent, return, right, sleep, space, tab, up, wakeup, e.g. {\"action\":\"press\",\"key\":\"enter\"}. No step was performed.",
        ),
        (
            "a step that is not an object",
            Some(json!(["read_screen"])),
            "Step 1 needs to be an object such as {\"action\":\"tap_text\",\"text\":\"Search\"}. No step was performed.",
        ),
        (
            "11 steps",
            Some(eleven),
            "A batch runs at most 10 steps, not 11; split them into several batches. No step was performed.",
        ),
        ("no steps", None, no_steps),
        ("an empty step list", Some(json!([])), no_steps),
        (
            "an empty list as text, after a valid step",
            Some(
                json!([{ "action": "tap", "x": 540, "y": 1200 }, { "action": "type_text", "text": [] }]),
            ),
            "Step 2 (type_text) needs text as a single value, not a list or an object, e.g. {\"action\":\"type_text\",\"text\":\"iPad mini\"}. No step was performed.",
        ),
        (
            "a negative match index",
            Some(json!([{ "action": "tap_text", "text": "Search", "index": -1 }])),
            bad_index,
        ),
        (
            "a y off the screen",
            Some(json!([{ "action": "tap", "x": 1, "y": -1 }])),
            off_screen,
        ),
        (
            "an x past 10000",
            Some(json!([{ "action": "tap", "x": 10001, "y": 2 }])),
            off_screen,
        ),
        (
            "a coordinate that is not a number",
            Some(json!([{ "action": "tap", "x": true, "y": 1200 }])),
            off_screen,
        ),
        (
            "a blank coordinate string",
            Some(json!([{ "action": "tap", "x": " ", "y": 1200 }])),
            off_screen,
        ),
        (
            "a negative wait",
            Some(json!([{ "action": "wait", "seconds": -1 }])),
            bad_wait,
        ),
        (
            "a negative wait on another action",
            Some(json!([{ "action": "tap", "x": 1, "y": 2, "seconds": -1 }])),
            separate_wait_3,
        ),
        (
            "a clear that is not true or false",
            Some(json!([{ "action": "type_text", "text": "x", "clear": "yes" }])),
            "Step 1 (type_text) needs clear as true or false, e.g. {\"action\":\"type_text\",\"text\":\"iPad mini\",\"clear\":true}. No step was performed.",
        ),
        (
            "true or false as text",
            Some(json!([{ "action": "type_text", "text": false }])),
            "Step 1 (type_text) needs text as a string, not true or false, e.g. {\"action\":\"type_text\",\"text\":\"iPad mini\"}. No step was performed.",
        ),
        (
            "a wait given as true",
            Some(json!([{ "action": "wait", "seconds": true }])),
            bad_wait,
        ),
        (
            "a serial on a step",
            Some(json!([{ "action": "tap", "x": 1, "y": 2, "serial": "B" }])),
            "Step 1 names a serial, but a batch runs on one phone; set serial once beside steps, e.g. {\"serial\":\"B\",\"steps\":[{\"action\":\"read_screen\"}]}. No step was performed.",
        ),
        (
            "a serial on a step that is not text",
            Some(json!([{ "action": "read_screen", "serial": ["B"] }])),
            "Step 1 names a serial, but a batch runs on one phone; set serial once beside steps, e.g. {\"serial\":\"<serial>\",\"steps\":[{\"action\":\"read_screen\"}]}. No step was performed.",
        ),
        (
            "an action given as a list",
            Some(json!([{ "action": ["read_screen"] }])),
            no_action,
        ),
        (
            "a missing field before a list",
            Some(json!([{ "action": "tap", "x": [1] }])),
            "Step 1 (tap) needs y, e.g. {\"action\":\"tap\",\"x\":540,\"y\":1200}. No step was performed.",
        ),
        (
            "a zero wait on another action",
            Some(json!([{ "action": "tap", "x": 1, "y": 2, "seconds": 0 }])),
            "Step 1 (tap) does not take seconds; put a separate {\"action\":\"wait\",\"seconds\":0} step after it. No step was performed.",
        ),
        (
            "an endless wait on another action",
            Some(json!([{ "action": "tap", "x": 1, "y": 2, "seconds": "Infinity" }])),
            separate_wait_3,
        ),
        (
            "a list as a wait on another action",
            Some(json!([{ "action": "tap", "x": 1, "y": 2, "seconds": [5] }])),
            separate_wait_3,
        ),
        (
            "a swipe shorter than 50 pixels",
            Some(json!([{ "action": "swipe", "direction": "up", "distance": 10 }])),
            bad_swipe,
        ),
        (
            "a swipe step lasting 2001 ms",
            Some(json!([{ "action": "swipe", "direction": "up", "duration_ms": 2001 }])),
            bad_swipe,
        ),
        (
            "a tap held for 0 ms",
            Some(json!([{ "action": "tap", "x": 540, "y": 900, "duration_ms": 0 }])),
            bad_hold,
        ),
        (
            "a tap held for 49 ms",
            Some(json!([{ "action": "tap", "x": 540, "y": 900, "duration_ms": 49 }])),
            bad_hold,
        ),
        (
            "a tap held for 2001 ms",
            Some(json!([{ "action": "tap", "x": 540, "y": 900, "duration_ms": 2001 }])),
            bad_hold,
        ),
        (
            "a distance on an action that is not swipe",
            Some(json!([{ "action": "press", "key": "enter", "distance": 400 }])),
            "Step 1 (press) does not take distance, which belongs to swipe; write it like {\"action\":\"press\",\"key\":\"enter\"}. No step was performed.",
        ),
        (
            "a duration on an action that is neither tap nor swipe",
            Some(json!([{ "action": "press", "key": "enter", "duration_ms": 1000 }])),
            "Step 1 (press) does not take duration_ms, which belongs to tap or swipe; write it like {\"action\":\"press\",\"key\":\"enter\"}. No step was performed.",
        ),
    ];
    for (case, raw, error) in cases {
        assert_eq!(parse_steps(raw.as_ref()), Err(error.to_owned()), "{case}");
    }
}

#[test]
fn refuses_a_list_or_an_object_as_any_field_of_a_step() {
    let valid = [
        json!({ "action": "open_app", "name": "Settings" }),
        json!({ "action": "tap_text", "text": "Search", "exact": true, "index": 1 }),
        json!({ "action": "tap", "x": 540, "y": 1200 }),
        json!({ "action": "swipe", "direction": "up" }),
        json!({ "action": "type_text", "text": "iPad mini" }),
        json!({ "action": "press", "key": "enter" }),
        json!({ "action": "wait", "seconds": 3 }),
    ];
    for step in valid {
        let action = step["action"].as_str().unwrap().to_owned();
        for field in step
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| *key != "action")
        {
            for nested in [json!(["hello", "world"]), json!({ "value": 1 })] {
                let mut step = step.clone();
                step[field] = nested;
                let error = parse_steps(Some(&json!([step]))).unwrap_err();
                assert!(
                    error.starts_with(&format!("Step 1 ({action}) needs {field} as a single value, not a list or an object, e.g. {{\"action\":\"{action}\""))
                        && error.ends_with("}. No step was performed."),
                    "{error}"
                );
            }
        }
    }
}

struct Run {
    performed: Vec<String>,
    claims: usize,
    text: String,
    is_error: bool,
}

fn run(steps: Value, fail_at: usize, refuse_before: usize, refusal: &str) -> Run {
    let performed = Mutex::new(Vec::new());
    let claims = AtomicUsize::new(0);
    let steps: Vec<Map<String, Value>> = steps
        .as_array()
        .unwrap()
        .iter()
        .map(|step| object(step.clone()))
        .collect();
    let result = run_steps(
        "FAKE123",
        &steps,
        &|_| {
            if claims.fetch_add(1, Ordering::SeqCst) + 2 == refuse_before {
                Err(refusal.to_owned())
            } else {
                Ok(())
            }
        },
        &|serial, step| {
            let action = step["action"].as_str().unwrap();
            let mut performed = performed.lock().unwrap();
            performed.push(format!("{serial} {action}"));
            if performed.len() == fail_at {
                return Err("No visible Android text matches \"Buy\"".into());
            }
            Ok(match action {
                "tap" => "Tapped 540,1200",
                "tap_text" => "Tapped \"Search\"",
                "press" => "Pressed enter",
                _ => SCREEN,
            }
            .into())
        },
    );
    Run {
        performed: performed.into_inner().unwrap(),
        claims: claims.into_inner(),
        text: text_of(&result).to_owned(),
        is_error: result["isError"] == true,
    }
}

#[test]
fn runs_batch_steps_in_order() {
    let (tap, tap_text, press, read) = (
        json!({ "action": "tap", "x": 540, "y": 1200 }),
        json!({ "action": "tap_text", "text": "Search" }),
        json!({ "action": "press", "key": "enter" }),
        json!({ "action": "read_screen" }),
    );
    let failed = format!(
        "No visible Android text matches \"Buy\". Its effect is unknown; call read_screen or screenshot before trying it again. {EARLIER_AND_LATER}"
    );
    let cases = [
        (
            "acts without reading the screen when no step asks",
            json!([tap]),
            0,
            0,
            vec!["FAKE123 tap"],
            0,
            "1. tap: Tapped 540,1200".to_owned(),
            false,
        ),
        (
            "shows the screen under a read_screen step",
            json!([tap, read]),
            0,
            0,
            vec!["FAKE123 tap", "FAKE123 read_screen"],
            1,
            format!("1. tap: Tapped 540,1200\n2. read_screen:\n{SCREEN}"),
            false,
        ),
        (
            "stops at a failing step 2 without an error flag",
            json!([tap_text, tap_text, read]),
            2,
            0,
            vec!["FAKE123 tap_text", "FAKE123 tap_text"],
            1,
            format!("1. tap_text: Tapped \"Search\"\nStep 2 failed: {failed}"),
            false,
        ),
        (
            "flags an error when step 1 fails",
            json!([tap_text, read]),
            1,
            0,
            vec!["FAKE123 tap_text"],
            0,
            format!("Step 1 failed: {failed}"),
            true,
        ),
        (
            "stops when the claim is refused before step 2",
            json!([tap, press, read]),
            0,
            2,
            vec!["FAKE123 tap"],
            1,
            format!(
                "1. tap: Tapped 540,1200\nStopped before step 2: {ENDED_TURN_TEXT} {EARLIER_AND_LATER}"
            ),
            false,
        ),
        (
            "rechecks the claim before every later step",
            json!([tap, press, read]),
            0,
            3,
            vec!["FAKE123 tap", "FAKE123 press"],
            2,
            format!(
                "1. tap: Tapped 540,1200\n2. press: Pressed enter\nStopped before step 3: {ENDED_TURN_TEXT} {EARLIER_AND_LATER}"
            ),
            false,
        ),
    ];
    for (case, steps, fail_at, refuse_before, performed, claims, text, is_error) in cases {
        let ran = run(steps, fail_at, refuse_before, ENDED_TURN_TEXT);
        assert_eq!(ran.performed, performed, "{case}");
        assert_eq!(ran.claims, claims, "{case}");
        assert_eq!(ran.text, text, "{case}");
        assert_eq!(ran.is_error, is_error, "{case}");
    }
}

#[test]
fn does_not_call_a_half_done_batch_unperformed_when_the_claim_is_refused() {
    let steps =
        json!([{ "action": "tap", "x": 540, "y": 1200 }, { "action": "press", "key": "enter" }]);
    for (refusal, said) in [
        (
            BUSY_TEXT,
            "Another thread is using the phone. Pause phone work until that thread finishes, then read the screen again before acting",
        ),
        (
            "OpenMyBot could not be reached to reserve the phone. This call was not performed; try again.",
            "OpenMyBot could not be reached to reserve the phone",
        ),
        (PERSON_TEXT, PERSON_SAID),
        (
            HANDED_BACK_TEXT,
            "The person has handed the phone back. Call read_screen, then continue the task",
        ),
        (
            WAITED_TEXT,
            "The phone is free now, but this call had to wait for it. Call again: the next call goes through at once. If you meant to tap or type from an earlier read_screen, call read_screen again first: the screen may have changed while you waited",
        ),
    ] {
        assert_eq!(
            run(steps.clone(), 0, 2, refusal).text,
            format!("1. tap: Tapped 540,1200\nStopped before step 2: {said}. {EARLIER_AND_LATER}")
        );
    }
}

#[test]
fn waits_2_s_by_default_and_at_most_60_s() {
    assert_eq!(
        wait_plan(None),
        (Duration::from_secs(2), "Waited 2 s".into())
    );
    assert_eq!(
        wait_plan(Some(&json!(75))),
        (
            Duration::from_secs(60),
            "Waited 60 s (a wait is at most 60 s)".into()
        )
    );
    assert_eq!(
        wait_plan(Some(&json!(0.4))),
        (Duration::from_millis(400), "Waited 0.4 s".into())
    );
}

#[test]
fn keeps_every_schema_flat() {
    let listed = json!({ "tools": *TOOLS }).to_string();
    for keyword in ["oneOf", "anyOf", "allOf", "const", "format"] {
        assert!(!listed.contains(&format!("\"{keyword}\":")), "{keyword}");
    }
}

#[test]
fn offers_the_shared_step_tools_and_wait_as_steps_each_field_naming_its_action() {
    let step_tools = [
        "open_app",
        "tap_text",
        "tap",
        "swipe",
        "type_text",
        "press",
        "read_screen",
    ];
    let batch = &tool("batch")["inputSchema"]["properties"];
    let steps = &batch["steps"];
    let fields = &steps["items"]["properties"];
    assert_eq!(
        fields["action"]["enum"],
        json!([step_tools.as_slice(), &["wait"]].concat())
    );
    assert_eq!(steps["maxItems"], 10);
    assert_eq!(batch["serial"], json!({ "type": "string" }));
    for name in step_tools {
        let own = tool(name)["inputSchema"]["properties"].as_object().unwrap();
        for field in own.keys().filter(|key| *key != "serial") {
            let description = fields[field]["description"].as_str().unwrap();
            let owners: Vec<&str> = description
                .split(": ")
                .next()
                .unwrap()
                .split(" and ")
                .collect();
            assert!(owners.contains(&name), "{name}.{field}");
        }
    }
    assert_eq!(
        fields["seconds"]["description"],
        "wait: how long to wait, 0 to 60, default 2."
    );
    assert_eq!(
        fields["index"]["description"],
        "tap_text: which match of the text, from 0."
    );
}

#[test]
fn describes_batch_as_designed() {
    assert_eq!(
        tool("batch")["description"],
        "Run up to 10 phone steps in order in one call. A step is one of open_app, tap_text, tap, swipe, type_text, press, read_screen or wait, with that tool's fields: {action, ...fields}. Add read_screen as the last step to see the result; the batch returns the screen only at a read_screen step. A wait step (0 to 60 s) gives content time to load. It stops at the first failing step. End a batch where the next screen is uncertain, such as after a step that may open a dialog, and read it before acting further. Example: {\"steps\":[{\"action\":\"tap_text\",\"text\":\"Search\"},{\"action\":\"type_text\",\"text\":\"iPad mini\"},{\"action\":\"press\",\"key\":\"enter\"},{\"action\":\"wait\",\"seconds\":3},{\"action\":\"read_screen\"}]}"
    );
}

#[test]
fn points_read_screen_and_the_actions_at_batch() {
    assert_eq!(
        tool("read_screen")["description"],
        "Read visible text, accessibility labels, resource ids, and pixel bounds from the connected Android screen. Use it before choosing what to act on. To act and see the result in one call, put the action and read_screen in one batch."
    );
    for name in ["open_app", "tap_text", "tap", "swipe", "type_text", "press"] {
        let description = tool(name)["description"].as_str().unwrap();
        assert!(description.ends_with(
            ". To do several steps, or to act and then read the screen, in one call, use batch."
        ));
        assert!(!description.contains("then use read_screen to verify"));
    }
}

#[test]
fn offers_swipe_a_start_a_distance_and_a_duration_and_tap_a_duration_to_hold_as_designed() {
    assert_eq!(
        tool("swipe")["description"],
        "Swipe the Android screen in a direction. By default the finger moves half the screen through the centre in 260 ms. To scroll a list, a pane or a picker wheel by a chosen amount, give x and y (where the finger starts), distance (pixels it moves) and duration_ms (longer is slower). To do several steps, or to act and then read the screen, in one call, use batch."
    );
    assert_eq!(
        tool("swipe")["inputSchema"],
        json!({ "type": "object", "properties": { "direction": { "type": "string", "enum": ["up", "down", "left", "right"] }, "x": { "type": "number" }, "y": { "type": "number" }, "distance": { "type": "number" }, "duration_ms": { "type": "integer" }, "serial": { "type": "string" } }, "required": ["direction"] })
    );
    assert_eq!(
        tool("tap")["description"],
        "Tap Android screen pixel coordinates obtained from read_screen or screenshot. Add duration_ms to hold the tap; about 1000 is a long press. To do several steps, or to act and then read the screen, in one call, use batch."
    );
    assert_eq!(
        tool("tap")["inputSchema"],
        json!({ "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" }, "duration_ms": { "type": "integer" }, "serial": { "type": "string" } }, "required": ["x", "y"] })
    );
}

#[test]
fn tells_a_step_what_distance_and_duration_ms_mean_naming_their_actions() {
    let fields = &tool("batch")["inputSchema"]["properties"]["steps"]["items"]["properties"];
    assert_eq!(
        fields["distance"],
        json!({ "type": "number", "description": "swipe: pixels the finger moves, 50 to 10000, default half the screen." })
    );
    assert_eq!(
        fields["duration_ms"],
        json!({ "type": "integer", "description": "tap and swipe: milliseconds a tap is held or a swipe takes, 50 to 2000; without it a tap is not held and a swipe takes 260." })
    );
}

#[test]
fn tells_the_bot_that_other_text_needs_adbkeyboard_switched_on_not_chosen_as_the_keyboard() {
    assert!(tool("type_text")["description"].as_str().unwrap().contains(
        "other text, such as Chinese, emoji or +, needs the ADBKeyBoard app switched on in the phone's keyboard list."
    ));
}

#[test]
fn keeps_serial_out_of_a_steps_fields() {
    assert!(
        tool("batch")["inputSchema"]["properties"]["steps"]["items"]["properties"]
            .get("serial")
            .is_none()
    );
}

#[test]
fn keeps_the_batch_hint_off_the_tools_that_cannot_be_steps() {
    for name in ["status", "screenshot", "list_apps"] {
        assert!(
            !tool(name)["description"]
                .as_str()
                .unwrap()
                .contains("batch")
        );
    }
}

const DEVICE_LIST: &str =
    "List of devices attached\nUSB123 device product:husky model:Pixel_8 usb:1-2 transport_id:4\n";
const SCREEN_XML: &str = r#"<?xml version="1.0"?><hierarchy><node text="Where to?" resource-id="com.ubercab:id/input" class="android.widget.TextView" content-desc="Destination" bounds="[12,100][400,180]" /></hierarchy>"#;
const WHERE_TO: &str =
    "0: \"Where to? · Destination\" bounds=12,100,400,180 class=android.widget.TextView";
const SAVED_DUMP: &str = "/data/local/tmp/openmaus-window.xml";
const DEVICES: [&str; 2] = ["devices", "-l"];
const APPS: [&str; 9] = [
    "shell",
    "cmd",
    "package",
    "query-activities",
    "--brief",
    "-a",
    "android.intent.action.MAIN",
    "-c",
    "android.intent.category.LAUNCHER",
];
const DUMP: [&str; 4] = ["shell", "uiautomator", "dump", "/dev/tty"];
const SIZE: [&str; 3] = ["shell", "wm", "size"];

fn on_phone(command: &[&str]) -> Vec<String> {
    [words(&["-s", "USB123"]), words(command)].concat()
}

fn save_read_and_remove() -> Vec<String> {
    on_phone(&[
        "shell",
        &format!(
            "rm -f {SAVED_DUMP}; uiautomator dump {SAVED_DUMP} >/dev/null && cat {SAVED_DUMP}; status=$?; rm -f {SAVED_DUMP}; exit $status"
        ),
    ])
}

/// A USB phone that grants every claim but the ones `refusals` names by their order, from 0.
struct Phone {
    commands: Commands,
    mid_call: Mutex<Vec<bool>>,
    refusals: Vec<usize>,
    size: &'static str,
}

impl Phone {
    fn new(refusals: &[usize]) -> Self {
        Phone {
            commands: Mutex::new(Vec::new()),
            mid_call: Mutex::new(Vec::new()),
            refusals: refusals.to_vec(),
            size: "Physical size: 1080x1920\n",
        }
    }

    fn call(&self, name: &str, args: Value) -> Value {
        let adb = |args: &[&str]| -> Outcome<Vec<u8>> {
            self.commands.lock().unwrap().push(words(args));
            let line = args.join(" ");
            let replies: [(&str, Vec<u8>); 5] = [
                ("devices -l", DEVICE_LIST.into()),
                (
                    "uiautomator dump",
                    format!("{SCREEN_XML}UI hierchary dumped to: /dev/tty\n").into(),
                ),
                (
                    "screencap",
                    vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
                ),
                (
                    "query-activities",
                    "1 activities found:\n  com.ubercab/.presidio.RootActivity\n".into(),
                ),
                ("wm size", self.size.into()),
            ];
            Ok(replies
                .into_iter()
                .find(|(part, _)| line.contains(part))
                .map(|(_, reply)| reply)
                .unwrap_or_default())
        };
        let ensure_claim = |in_call: bool| {
            let mut asked = self.mid_call.lock().unwrap();
            asked.push(in_call);
            if self.refusals.contains(&(asked.len() - 1)) {
                Err(PERSON_TEXT.to_owned())
            } else {
                Ok(())
            }
        };
        call_phone_tool(&usb_host(), name, &object(args), &ensure_claim, &adb)
    }

    fn sent(&self) -> Vec<Vec<String>> {
        sent(&self.commands)
    }

    fn claims(&self) -> usize {
        self.mid_call.lock().unwrap().len()
    }
}

fn device_commands(commands: &[&[&str]]) -> Vec<Vec<String>> {
    [
        vec![words(&DEVICES)],
        commands.iter().map(|command| on_phone(command)).collect(),
    ]
    .concat()
}

#[test]
fn each_tool_sends_its_commands_when_every_claim_is_granted() {
    let swipe =
        |from_x: &'static str,
         from_y: &'static str,
         to_x: &'static str,
         to_y: &'static str,
         ms: &'static str| { ["shell", "input", "swipe", from_x, from_y, to_x, to_y, ms] };
    let tap = |x: &'static str, y: &'static str| ["shell", "input", "tap", x, y];
    let cases: Vec<(&str, Value, Vec<Vec<&str>>, &str)> = vec![
        ("status", json!({}), vec![], "\"serial\": \"USB123\""),
        ("read_screen", json!({}), vec![DUMP.to_vec()], WHERE_TO),
        (
            "screenshot",
            json!({}),
            vec![vec!["exec-out", "screencap", "-p"]],
            "Android screenshot from USB123",
        ),
        ("list_apps", json!({}), vec![APPS.to_vec()], "com.ubercab"),
        (
            "open_app",
            json!({ "name": "Uber" }),
            vec![
                APPS.to_vec(),
                vec![
                    "shell",
                    "monkey",
                    "-p",
                    "com.ubercab",
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "1",
                ],
            ],
            "Opened Uber (com.ubercab)",
        ),
        (
            "tap_text",
            json!({ "text": "Where to?" }),
            vec![DUMP.to_vec(), tap("206", "140").to_vec()],
            "Tapped \"Where to?\"",
        ),
        (
            "tap",
            json!({ "x": 10, "y": 20 }),
            vec![tap("10", "20").to_vec()],
            "Tapped 10,20",
        ),
        (
            "tap",
            json!({ "x": 540, "y": 900, "duration_ms": 1000 }),
            vec![swipe("540", "900", "540", "900", "1000").to_vec()],
            "Pressed 540,900 for 1000 ms",
        ),
        (
            "tap",
            json!({ "x": 540, "y": 900, "duration_ms": null }),
            vec![tap("540", "900").to_vec()],
            "Tapped 540,900",
        ),
        (
            "tap",
            json!({ "x": 10.4, "y": 20.6 }),
            vec![tap("10", "21").to_vec()],
            "Tapped 10,21",
        ),
        (
            "tap",
            json!({ "x": 540, "y": 900, "duration_ms": "" }),
            vec![tap("540", "900").to_vec()],
            "Tapped 540,900",
        ),
        (
            "tap",
            json!({ "x": 540, "y": 900, "duration_ms": 50 }),
            vec![swipe("540", "900", "540", "900", "50").to_vec()],
            "Pressed 540,900 for 50 ms",
        ),
        (
            "tap",
            json!({ "x": 540, "y": 900, "duration_ms": "999.6" }),
            vec![swipe("540", "900", "540", "900", "1000").to_vec()],
            "Pressed 540,900 for 1000 ms",
        ),
        (
            "swipe",
            json!({ "direction": "up" }),
            vec![
                SIZE.to_vec(),
                swipe("540", "1440", "540", "480", "260").to_vec(),
            ],
            "Swiped up",
        ),
        (
            "swipe",
            json!({ "direction": "down", "x": 300, "y": 1430, "distance": 375, "duration_ms": 1500 }),
            vec![
                SIZE.to_vec(),
                swipe("300", "1430", "300", "1805", "1500").to_vec(),
            ],
            "Swiped from 300,1430 to 300,1805 in 1500 ms",
        ),
        (
            "swipe",
            json!({ "direction": "left", "distance": 300 }),
            vec![
                SIZE.to_vec(),
                swipe("810", "960", "510", "960", "260").to_vec(),
            ],
            "Swiped from 810,960 to 510,960 in 260 ms",
        ),
        (
            "swipe",
            json!({ "direction": "up", "x": "300" }),
            vec![
                SIZE.to_vec(),
                swipe("300", "1440", "300", "480", "260").to_vec(),
            ],
            "Swiped from 300,1440 to 300,480 in 260 ms",
        ),
        (
            "swipe",
            json!({ "direction": "up", "x": "", "y": null, "distance": null, "duration_ms": null }),
            vec![
                SIZE.to_vec(),
                swipe("540", "1440", "540", "480", "260").to_vec(),
            ],
            "Swiped up",
        ),
        (
            "swipe",
            json!({ "direction": "up", "distance": 49.6 }),
            vec![
                SIZE.to_vec(),
                swipe("540", "1440", "540", "1390", "260").to_vec(),
            ],
            "Swiped from 540,1440 to 540,1390 in 260 ms",
        ),
        (
            "swipe",
            json!({ "direction": "down" }),
            vec![
                SIZE.to_vec(),
                swipe("540", "480", "540", "1440", "260").to_vec(),
            ],
            "Swiped down",
        ),
        (
            "swipe",
            json!({ "direction": "left" }),
            vec![
                SIZE.to_vec(),
                swipe("810", "960", "270", "960", "260").to_vec(),
            ],
            "Swiped left",
        ),
        (
            "swipe",
            json!({ "direction": "right" }),
            vec![
                SIZE.to_vec(),
                swipe("270", "960", "810", "960", "260").to_vec(),
            ],
            "Swiped right",
        ),
        (
            "swipe",
            json!({ "direction": "up", "duration_ms": 2000.4 }),
            vec![
                SIZE.to_vec(),
                swipe("540", "1440", "540", "480", "2000").to_vec(),
            ],
            "Swiped from 540,1440 to 540,480 in 2000 ms",
        ),
        (
            "swipe",
            json!({ "direction": "up", "y": 1000 }),
            vec![
                SIZE.to_vec(),
                swipe("540", "1000", "540", "40", "260").to_vec(),
            ],
            "Swiped from 540,1000 to 540,40 in 260 ms",
        ),
        (
            "swipe",
            json!({ "direction": "down", "x": 0, "y": 0 }),
            vec![SIZE.to_vec(), swipe("0", "0", "0", "960", "260").to_vec()],
            "Swiped from 0,0 to 0,960 in 260 ms",
        ),
        (
            "swipe",
            json!({ "direction": "right", "x": 10000, "y": 10000, "distance": 10000 }),
            vec![
                SIZE.to_vec(),
                swipe("10000", "10000", "20000", "10000", "260").to_vec(),
            ],
            "Swiped from 10000,10000 to 20000,10000 in 260 ms",
        ),
        (
            "type_text",
            json!({ "text": "hi" }),
            vec![vec!["shell", "input", "text", "hi"]],
            "Typed text into the focused Android field",
        ),
        (
            "press",
            json!({ "key": "home" }),
            vec![vec!["shell", "input", "keyevent", "KEYCODE_HOME"]],
            "Pressed home",
        ),
    ];
    for (name, args, commands, text) in cases {
        let phone = Phone::new(&[]);
        let result = phone.call(name, args.clone());
        assert!(result.get("isError").is_none(), "{name} {args}");
        assert_eq!(result["content"][0]["type"], "text");
        assert!(
            text_of(&result).contains(text),
            "{name} {args}: {}",
            text_of(&result)
        );
        let commands: Vec<&[&str]> = commands.iter().map(Vec::as_slice).collect();
        assert_eq!(phone.sent(), device_commands(&commands), "{name} {args}");
        assert_eq!(phone.claims(), 1 + commands.len(), "{name} {args}");
    }
}

#[test]
fn swipe_and_tap_refuse_fields_out_of_range_and_send_nothing_to_the_phone() {
    let swipe_error = "swipe needs x and y from 0 to 10000, distance from 50 to 10000 and duration_ms from 50 to 2000, e.g. {\"direction\":\"up\",\"x\":300,\"y\":1400,\"distance\":400,\"duration_ms\":800}";
    let tap_error =
        "tap needs duration_ms from 50 to 2000, e.g. {\"x\":540,\"y\":900,\"duration_ms\":1000}";
    let fields = [
        json!({ "distance": 0 }),
        json!({ "distance": 49 }),
        json!({ "distance": -5 }),
        json!({ "distance": 10001 }),
        json!({ "distance": "abc" }),
        json!({ "duration_ms": 0 }),
        json!({ "duration_ms": 0.4 }),
        json!({ "duration_ms": 49 }),
        json!({ "duration_ms": 2001 }),
        json!({ "x": -1 }),
        json!({ "y": 10001 }),
        json!({ "x": 10001 }),
        json!({ "y": -1 }),
        json!({ "distance": 49.4 }),
        json!({ "x": true }),
    ];
    let mut cases: Vec<(&str, Value, &str)> = fields
        .into_iter()
        .map(|field| {
            let mut args = json!({ "direction": "up" });
            args.as_object_mut().unwrap().extend(object(field));
            ("swipe", args, swipe_error)
        })
        .collect();
    cases.extend([0, 49, 2001].map(|duration_ms| {
        (
            "tap",
            json!({ "x": 540, "y": 900, "duration_ms": duration_ms }),
            tap_error,
        )
    }));
    for (name, args, error) in cases {
        let phone = Phone::new(&[]);
        assert_eq!(
            phone.call(name, args.clone()),
            failed(error),
            "{name} {args}"
        );
        assert_eq!(phone.sent(), device_commands(&[]));
    }
}

#[test]
fn swipe_refuses_an_unknown_direction_once_it_has_read_the_screen_size_and_swipes_nothing() {
    for direction in ["sideways", "constructor", "__proto__", "toString"] {
        let phone = Phone::new(&[]);
        assert_eq!(
            phone.call("swipe", json!({ "direction": direction })),
            failed("Invalid swipe direction")
        );
        assert_eq!(phone.sent(), device_commands(&[&SIZE]));
    }
}

#[test]
fn only_a_calls_first_claim_may_wait_for_a_person_each_one_before_a_command_says_it_comes_from_the_middle_of_the_call()
 {
    let phone = Phone::new(&[]);
    phone.call("tap_text", json!({ "text": "Where to?" }));
    assert_eq!(*phone.mid_call.lock().unwrap(), [false, true, true]);
}

#[test]
fn runs_no_adb_command_when_the_call_is_refused_at_its_start() {
    for name in ["status", "tap"] {
        let phone = Phone::new(&[0]);
        assert_eq!(
            phone.call(name, json!({ "x": 10, "y": 20 })),
            failed(PERSON_TEXT)
        );
        assert!(phone.sent().is_empty());
    }
}

#[test]
fn sends_nothing_to_the_phone_when_a_person_takes_it_during_the_device_list() {
    for name in ["screenshot", "read_screen"] {
        let phone = Phone::new(&[1]);
        assert_eq!(phone.call(name, json!({})), failed(PERSON_TEXT));
        assert_eq!(phone.sent(), device_commands(&[]));
    }
}

#[test]
fn tap_text_does_not_tap_when_a_person_takes_the_phone_during_its_screen_read() {
    let phone = Phone::new(&[2]);
    assert_eq!(
        phone.call("tap_text", json!({ "text": "Where to?" })),
        failed(PERSON_TEXT)
    );
    assert_eq!(phone.sent(), device_commands(&[&DUMP]));
}

const TAP: [&str; 5] = ["shell", "input", "tap", "10", "20"];

#[test]
fn a_batch_claims_before_each_command_of_a_step_and_again_before_each_later_step_and_only_its_first_claim_may_wait_for_a_person()
 {
    let phone = Phone::new(&[]);
    assert_eq!(
        phone.call("batch", json!({ "steps": [{ "action": "tap", "x": 10, "y": 20 }, { "action": "tap_text", "text": "Where to?" }] })),
        said("1. tap: Tapped 10,20\n2. tap_text: Tapped \"Where to?\"")
    );
    assert_eq!(
        phone.sent(),
        device_commands(&[&TAP, &DUMP, &["shell", "input", "tap", "206", "140"]])
    );
    assert_eq!(
        *phone.mid_call.lock().unwrap(),
        [false, true, true, true, true]
    );
}

#[test]
fn a_batch_step_swipes_by_the_distance_it_gives() {
    let phone = Phone::new(&[]);
    assert_eq!(
        phone.call("batch", json!({ "steps": [{ "action": "swipe", "direction": "up", "distance": "400" }, { "action": "read_screen" }] })),
        said(&format!("1. swipe: Swiped from 540,1440 to 540,1040 in 260 ms\n2. read_screen:\n{WHERE_TO}"))
    );
    assert_eq!(
        phone.sent(),
        device_commands(&[
            &SIZE,
            &[
                "shell", "input", "swipe", "540", "1440", "540", "1040", "260"
            ],
            &DUMP
        ])
    );
}

#[test]
fn swipe_sends_whole_numbers_for_a_screen_whose_width_and_height_are_odd() {
    let phone = Phone {
        size: "Physical size: 1081x1921\n",
        ..Phone::new(&[])
    };
    phone.call("swipe", json!({ "direction": "up" }));
    assert_eq!(
        phone.sent(),
        device_commands(&[
            &SIZE,
            &[
                "shell", "input", "swipe", "541", "1441", "541", "480", "260"
            ]
        ])
    );
}

#[test]
fn a_held_tap_answers_with_the_point_and_the_time_it_was_pressed_and_nothing_more() {
    assert_eq!(
        Phone::new(&[]).call("tap", json!({ "x": 540, "y": 900, "duration_ms": 1000 })),
        said("Pressed 540,900 for 1000 ms")
    );
}

#[test]
fn a_batch_reports_a_person_taking_the_phone_between_two_commands_of_a_step_as_that_step_failing_an_error_only_at_step_1()
 {
    let tap = json!({ "action": "tap", "x": 10, "y": 20 });
    let tap_text = json!({ "action": "tap_text", "text": "Where to?" });
    let cases = [
        (1, json!([tap_text]), 2, "", true, device_commands(&[&DUMP])),
        (
            2,
            json!([tap, tap_text]),
            4,
            "1. tap: Tapped 10,20\n",
            false,
            device_commands(&[&TAP, &DUMP]),
        ),
    ];
    for (n, steps, refused, done, is_error, sent) in cases {
        let phone = Phone::new(&[refused]);
        let text = format!(
            "{done}Step {n} failed: {PERSON_SAID}. Its effect is unknown; call read_screen or screenshot before trying it again. {EARLIER_AND_LATER}"
        );
        assert_eq!(
            phone.call("batch", json!({ "steps": steps })),
            if is_error { failed(&text) } else { said(&text) }
        );
        assert_eq!(phone.sent(), sent);
    }
}

#[test]
fn screenshot_returns_the_screen_capture_as_a_png_image() {
    let phone = Phone::new(&[]);
    let result = phone.call("screenshot", json!({}));
    assert_eq!(phone.sent()[1], on_phone(&["exec-out", "screencap", "-p"]));
    assert_eq!(
        result["content"][1],
        json!({ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" })
    );
}

/// adb for a phone whose `uiautomator dump /dev/tty` prints no XML, so the screen is read from a saved file. `file` is what that file holds
/// at first, `writes` and `exit` what `uiautomator dump` writes to it and exits with; `during_read` runs while the phone's
/// shell runs the command line that names the file.
struct SavingPhone<'a> {
    commands: Commands,
    file: Mutex<Option<String>>,
    writes: Option<String>,
    exit: i32,
    during_read: &'a (dyn Fn() + Sync),
}

impl<'a> SavingPhone<'a> {
    fn new(during_read: &'a (dyn Fn() + Sync)) -> Self {
        SavingPhone {
            commands: Mutex::new(Vec::new()),
            file: Mutex::new(None),
            writes: Some(SCREEN_XML.into()),
            exit: 0,
            during_read,
        }
    }

    fn adb(&self, args: &[&str]) -> Outcome<Vec<u8>> {
        self.commands.lock().unwrap().push(words(args));
        let line = args.join(" ");
        if line.contains("devices -l") {
            return Ok(DEVICE_LIST.into());
        }
        if !line.contains(SAVED_DUMP) {
            return Ok(Vec::new());
        }
        (self.during_read)();
        let mut file = self.file.lock().unwrap();
        let mut printed = String::new();
        let (mut last_exit, mut status) = (0, 0);
        for statement in args.last().unwrap().split("; ") {
            if statement == "status=$?" {
                status = last_exit;
            } else if statement == "exit $status" {
                if status != 0 {
                    return Err(format!("The phone's shell exited with {status}."));
                }
            } else {
                last_exit = 0;
                for command in statement.split(" && ") {
                    if last_exit != 0 {
                        break;
                    }
                    last_exit = if command == format!("rm -f {SAVED_DUMP}") {
                        *file = None;
                        0
                    } else if command == format!("uiautomator dump {SAVED_DUMP} >/dev/null") {
                        if let Some(writes) = &self.writes {
                            *file = Some(writes.clone());
                        }
                        self.exit
                    } else if command == format!("cat {SAVED_DUMP}") {
                        printed.push_str(file.as_deref().unwrap_or(""));
                        i32::from(file.is_none())
                    } else {
                        panic!("The fake phone cannot run: {command}");
                    };
                }
            }
        }
        Ok(printed.into_bytes())
    }

    fn call(&self, name: &str, ensure_claim: &(dyn Fn(bool) -> Outcome<()> + Sync)) -> Value {
        call_phone_tool(
            &usb_host(),
            name,
            &object(json!({ "text": "Where to?" })),
            ensure_claim,
            &|args| self.adb(args),
        )
    }

    fn naming_the_saved_dump(&self) -> Vec<Vec<String>> {
        sent(&self.commands)
            .into_iter()
            .filter(|command| command.join(" ").contains(SAVED_DUMP))
            .collect()
    }

    fn inputs(&self) -> usize {
        sent(&self.commands)
            .iter()
            .filter(|command| command.iter().any(|word| word == "input"))
            .count()
    }
}

fn leaves_the_saved_dump(commands: &[Vec<String>]) -> bool {
    commands
        .iter()
        .any(|command| !command.join(" ").contains(&format!("rm -f {SAVED_DUMP}")))
}

#[test]
fn read_screen_has_the_phone_save_a_dump_to_a_file_print_it_and_remove_it_in_one_command_under_one_claim()
 {
    let phone = SavingPhone::new(&|| {});
    let claims = AtomicUsize::new(0);
    let result = phone.call("read_screen", &|_| {
        claims.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert_eq!(result, said(WHERE_TO));
    assert_eq!(
        sent(&phone.commands),
        [device_commands(&[&DUMP]), vec![save_read_and_remove()]].concat()
    );
    assert!(!leaves_the_saved_dump(&phone.naming_the_saved_dump()));
    assert_eq!(claims.into_inner(), 3);
}

#[test]
fn read_screen_sends_no_command_that_leaves_the_saved_dump_on_the_phone_when_a_person_takes_it_during_the_read()
 {
    let taken = AtomicBool::new(false);
    let take = || taken.store(true, Ordering::SeqCst);
    let phone = SavingPhone::new(&take);
    phone.call("read_screen", &|_| {
        if taken.load(Ordering::SeqCst) {
            Err(PERSON_TEXT.into())
        } else {
            Ok(())
        }
    });
    assert_eq!(phone.naming_the_saved_dump().len(), 1);
    assert!(!leaves_the_saved_dump(&phone.naming_the_saved_dump()));
    assert_eq!(*phone.file.lock().unwrap(), None);
}

#[test]
fn fails_taps_nothing_and_leaves_no_file_when_the_phone_writes_no_whole_dump_with_an_older_saved_dump_still_there()
 {
    let older = SCREEN_XML.replace("[12,100][400,180]", "[12,900][400,980]");
    let part_of_a_dump = SCREEN_XML[..SCREEN_XML.find("</hierarchy>").unwrap()].to_owned();
    for name in ["read_screen", "tap_text"] {
        for (writes, exit) in [(None, 0), (Some(part_of_a_dump.clone()), 1)] {
            let phone = SavingPhone {
                file: Mutex::new(Some(older.clone())),
                writes,
                exit,
                ..SavingPhone::new(&|| {})
            };
            let result = phone.call(name, &|_| Ok(()));
            assert_eq!(result["isError"], true, "{name} {exit}");
            assert_eq!(phone.inputs(), 0);
            assert_eq!(*phone.file.lock().unwrap(), None);
        }
    }
}

const OTHER_TEXT: &str = "二手";
const OTHER_TEXT_ONLY_B64: &str = "5LqM5omL";

/// adb for a phone whose default keyboard is Baidu's and is up, with ADBKeyBoard switched on in its keyboard list and showing as soon as it is set.
/// `during` runs while adb runs each command.
struct OtherKeyboard<'a> {
    commands: Commands,
    switched: AtomicBool,
    during: &'a (dyn Fn(&str) -> Outcome<()> + Sync),
}

impl<'a> OtherKeyboard<'a> {
    fn new(during: &'a (dyn Fn(&str) -> Outcome<()> + Sync)) -> Self {
        OtherKeyboard {
            commands: Mutex::new(Vec::new()),
            switched: AtomicBool::new(false),
            during,
        }
    }

    fn adb(&self, args: &[&str]) -> Outcome<Vec<u8>> {
        self.commands.lock().unwrap().push(words(args));
        let line = args.join(" ");
        (self.during)(&line)?;
        if line == on_phone(&[&["shell"], SWITCH.as_slice()].concat()).join(" ") {
            self.switched.store(true, Ordering::SeqCst);
        }
        Ok(if line.contains("devices -l") {
            DEVICE_LIST
        } else if line.contains("default_input_method") {
            "com.baidu.input_huawei/.ImeService\n"
        } else if line.contains("ime list -s") {
            "com.baidu.input_huawei/.ImeService\ncom.android.adbkeyboard/.AdbIME\n"
        } else if !line.contains("dumpsys input_method") {
            ""
        } else if self.switched.load(Ordering::SeqCst) {
            SWITCHED_AND_SHOWN
        } else {
            BEFORE_THE_SWITCH
        }
        .into())
    }

    fn call(
        &self,
        name: &str,
        args: Value,
        ensure_claim: &(dyn Fn(bool) -> Outcome<()> + Sync),
    ) -> Value {
        call_phone_tool(&usb_host(), name, &object(args), ensure_claim, &|args| {
            self.adb(args)
        })
    }
}

fn shell(command: &[&str]) -> Vec<String> {
    on_phone(&[&["shell"], command].concat())
}

#[test]
fn type_text_sends_only_the_command_that_puts_the_persons_keyboard_back_once_a_person_takes_the_phone()
 {
    let step_refused = format!(
        "Step 1 failed: {PERSON_SAID}. Its effect is unknown; call read_screen or screenshot before trying it again. {EARLIER_AND_LATER}"
    );
    let (devices, keyboard, keyboards, input_state, switch, restore) = (
        words(&DEVICES),
        shell(&KEYBOARD),
        shell(&KEYBOARDS),
        shell(&INPUT_STATE),
        shell(&SWITCH),
        shell(&RESTORE),
    );
    let other = json!({ "text": OTHER_TEXT });
    let cases = vec![
        (
            "type_text",
            other.clone(),
            &devices,
            1,
            vec![&devices],
            PERSON_TEXT,
            2,
        ),
        (
            "type_text",
            other.clone(),
            &keyboard,
            1,
            vec![&devices, &keyboard],
            PERSON_TEXT,
            3,
        ),
        (
            "type_text",
            other.clone(),
            &keyboards,
            1,
            vec![&devices, &keyboard, &keyboards],
            PERSON_TEXT,
            4,
        ),
        (
            "type_text",
            other.clone(),
            &input_state,
            1,
            vec![&devices, &keyboard, &keyboards, &input_state, &restore],
            PERSON_TEXT,
            5,
        ),
        (
            "type_text",
            other.clone(),
            &switch,
            1,
            vec![
                &devices,
                &keyboard,
                &keyboards,
                &input_state,
                &switch,
                &restore,
            ],
            PERSON_TEXT,
            6,
        ),
        (
            "type_text",
            other.clone(),
            &input_state,
            2,
            vec![
                &devices,
                &keyboard,
                &keyboards,
                &input_state,
                &switch,
                &input_state,
                &restore,
            ],
            PERSON_TEXT,
            7,
        ),
        (
            "batch",
            json!({ "steps": [{ "action": "type_text", "text": OTHER_TEXT }] }),
            &input_state,
            2,
            vec![
                &devices,
                &keyboard,
                &keyboards,
                &input_state,
                &switch,
                &input_state,
                &restore,
            ],
            step_refused.as_str(),
            7,
        ),
    ];
    for (name, args, during, nth, sends, says, claims) in cases {
        let (taken, asked, seen) = (
            AtomicBool::new(false),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
        );
        let watch = |command: &str| {
            if command == during.join(" ") && seen.fetch_add(1, Ordering::SeqCst) + 1 == nth {
                taken.store(true, Ordering::SeqCst);
            }
            Ok(())
        };
        let phone = OtherKeyboard::new(&watch);
        let result = phone.call(name, args, &|_| {
            asked.fetch_add(1, Ordering::SeqCst);
            if taken.load(Ordering::SeqCst) {
                Err(PERSON_TEXT.into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result, failed(says), "{name} {nth}");
        let sends: Vec<Vec<String>> = sends.into_iter().cloned().collect();
        assert_eq!(sent(&phone.commands), sends, "{name} {nth}");
        assert_eq!(asked.into_inner(), claims, "{name} {nth}");
    }
}

#[test]
fn type_text_sends_no_broadcast_once_a_person_takes_the_phone_during_its_read_of_the_default_keyboard_when_that_is_adbkeyboard()
 {
    let taken = AtomicBool::new(false);
    let commands: Commands = Mutex::new(Vec::new());
    let adb = |args: &[&str]| -> Outcome<Vec<u8>> {
        commands.lock().unwrap().push(words(args));
        let line = args.join(" ");
        if line.contains("devices -l") {
            return Ok(DEVICE_LIST.into());
        }
        if !line.contains("default_input_method") {
            return Ok(Vec::new());
        }
        taken.store(true, Ordering::SeqCst);
        Ok(format!("{ADB_KEYBOARD}\n").into_bytes())
    };
    let result = call_phone_tool(
        &usb_host(),
        "type_text",
        &object(json!({ "text": OTHER_TEXT })),
        &|_| {
            if taken.load(Ordering::SeqCst) {
                Err(PERSON_TEXT.into())
            } else {
                Ok(())
            }
        },
        &adb,
    );
    assert_eq!(result, failed(PERSON_TEXT));
    assert_eq!(
        sent(&commands),
        [vec![words(&DEVICES)], vec![shell(&KEYBOARD)]].concat()
    );
}

#[test]
fn type_text_says_the_phone_is_still_on_adbkeyboard_when_adb_fails_from_the_switch_to_adbkeyboard_on()
 {
    let closed = AtomicBool::new(false);
    let switch = shell(&SWITCH).join(" ");
    let close = |command: &str| {
        if command == switch {
            closed.store(true, Ordering::SeqCst);
        }
        if closed.load(Ordering::SeqCst) {
            Err("error: closed".to_owned())
        } else {
            Ok(())
        }
    };
    let phone = OtherKeyboard::new(&close);
    let result = phone.call("type_text", json!({ "text": OTHER_TEXT }), &|_| Ok(()));
    assert_eq!(result, failed(STILL_ON_ADB_KEYBOARD));
    assert_eq!(
        sent(&phone.commands),
        [
            vec![words(&DEVICES)],
            vec![
                shell(&KEYBOARD),
                shell(&KEYBOARDS),
                shell(&INPUT_STATE),
                shell(&SWITCH),
                shell(&RESTORE)
            ]
        ]
        .concat()
    );
}

#[test]
fn type_text_says_the_phone_is_still_on_adbkeyboard_when_the_command_that_puts_the_persons_keyboard_back_fails()
 {
    let restore = shell(&RESTORE).join(" ");
    let fail_restore = |command: &str| {
        if command == restore {
            Err("error: closed".to_owned())
        } else {
            Ok(())
        }
    };
    let phone = OtherKeyboard::new(&fail_restore);
    let result = phone.call("type_text", json!({ "text": OTHER_TEXT }), &|_| Ok(()));
    assert_eq!(result, failed(STILL_ON_ADB_KEYBOARD));
    let broadcast = input(OTHER_TEXT_ONLY_B64);
    let broadcast: Vec<&str> = broadcast.iter().map(String::as_str).collect();
    assert_eq!(
        sent(&phone.commands),
        [
            vec![words(&DEVICES)],
            vec![
                shell(&KEYBOARD),
                shell(&KEYBOARDS),
                shell(&INPUT_STATE),
                shell(&SWITCH),
                shell(&INPUT_STATE),
                shell(&broadcast),
                shell(&RESTORE)
            ]
        ]
        .concat()
    );
}
