use std::sync::LazyLock;

use regress::Regex;
use serde_json::Value;

use crate::json::is_js_space;

pub const EXTERNAL_BROWSER_DENIAL: &str = "OpenMyBot blocked this command: it opens a browser window on the person's desktop and takes their focus. Use your own browser tools (agent_browser_*) instead. If they fail, retry once, then stop and tell the person what failed and what you needed. Do not open Chrome, Safari, Firefox, Edge or any URL through the shell, AppleScript or a script. A headless browser (--headless) is allowed.";

const MAX_DEPTH: usize = 4;
const BROWSER_NAME: &str = r"(?:google[ -]?chrome(?: for testing| canary| beta)?|chromium|chrome|microsoft[ -]?edge|msedge|brave(?: browser)?|firefox|safari|vivaldi|opera|arc|orion|zen(?: browser)?|dia)";
const WRAPPERS: [&str; 20] = [
    "sudo",
    "nohup",
    "exec",
    "time",
    "command",
    "builtin",
    "nice",
    "setsid",
    "caffeinate",
    "stdbuf",
    "env",
    "arch",
    "then",
    "do",
    "else",
    "elif",
    "if",
    "while",
    "until",
    "!",
];
const WRAPPER_VALUE_FLAGS: [&str; 4] = ["-u", "-g", "-n", "-t"];
const TIMEOUT_VALUE_FLAGS: [&str; 4] = ["-s", "-k", "--signal", "--kill-after"];
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "fish"];
const RUNNERS: [&str; 9] = [
    "npx", "pnpx", "bunx", "pnpm", "yarn", "npm", "dlx", "exec", "x",
];

macro_rules! pattern {
    ($name:ident, $source:expr, $flags:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| {
            Regex::with_flags(&$source, $flags).expect("a pattern written in this file compiles")
        });
    };
}

pattern!(
    BROWSER_APP,
    format!(r"(?:^|[^a-z0-9]){BROWSER_NAME}(?:\.app)?(?:$|[^a-z0-9])"),
    "i"
);
pattern!(
    BROWSER_BUNDLE,
    r"\b(?:com\.google\.chrome|com\.apple\.safari|com\.microsoft\.edgemac|org\.mozilla\.firefox|com\.brave\.browser|com\.vivaldi\.vivaldi|com\.operasoftware\.opera|company\.thebrowser\.browser|company\.thebrowser\.dia|app\.zen-browser\.zen)\b",
    "i"
);
pattern!(
    BROWSER_BINARY,
    r"^(?:google[ -]chrome(?:-stable|-beta|-unstable| for testing| canary)?|chromium(?:-browser)?|chrome|msedge|microsoft[ -]edge(?:-stable|-beta|-dev)?|brave(?:-browser| browser)?|firefox|vivaldi|opera|safari)$",
    ""
);
pattern!(
    BROWSER_APP_BUNDLE,
    r"(?:google chrome(?: for testing| canary)?|chromium|microsoft edge|brave browser|firefox|vivaldi|opera|(?<![a-z0-9])(?:zen|dia))\.app\b",
    "i"
);
pattern!(
    URL_ARGUMENT,
    r"^(?:https?|file|ftp|about|chrome|chrome-extension):",
    "i"
);
pattern!(PAGE_FILE, r"\.(?:html?|xhtml|mhtml)(?:[?#].*)?$", "i");
pattern!(TIMEOUT_DURATION, r"^\d+(?:\.\d+)?[smhd]?$", "");
pattern!(
    INTERPRETERS,
    r"^(?:python[0-9.]*|pypy[0-9.]*|node|nodejs|deno|bun|ruby|perl|php|tsx|ts-node|osascript|jxa|pwsh|powershell|swift|lua)$",
    ""
);
pattern!(HEADLESS_FLAG, r"^-{1,2}headless(?:=.*)?$", "i");
pattern!(EXECUTABLE_SUFFIX, r"\.(?:exe|cmd|bat)$", "i");
pattern!(ASSIGNMENT, r"^[A-Za-z_][A-Za-z0-9_]*=", "");
pattern!(REDIRECTION, r"^\d*[<>]", "");
pattern!(BARE_REDIRECTION, r"^\d*[<>]+$", "");
pattern!(APP_FLAG, r"^-[a-zA-Z]*[ab][a-zA-Z]*$", "");
pattern!(APP_OPTION, r"^--(?:app|bundle)=(.*)$", "");
pattern!(NOT_SHOWN_FLAG, r"^-[a-zA-Z]*[Reft][a-zA-Z]*$", "");
pattern!(BACKGROUND_FLAG, r"^-[a-zA-Z]*g[a-zA-Z]*$", "");
pattern!(INLINE_FLAG, r"^-[a-zA-Z]*c$", "");
pattern!(CMD_FLAG, r"^/[ck]$", "i");
pattern!(INFO_FLAG, r"^-{1,2}(?:version|v|help|h)$", "");
pattern!(
    WEBBROWSER_MODULE,
    r"\bwebbrowser\s*\.\s*(?:open|get)\b|-m\s+webbrowser\b",
    ""
);
pattern!(
    HEADED_OPTION,
    r"\bheadless\s*[:=]\s*(?:False|false|0)\b",
    ""
);
pattern!(HEADLESS_TEXT, r"--headless", "i");
pattern!(
    QUOTED_OPEN,
    r#"["'`]\s*(?:open|xdg-open|start)\s+(?:-\w+\s+)*["']?(?:https?:\/\/|file:\/\/|-a\b)"#,
    ""
);
pattern!(
    LISTED_OPEN,
    r#"\[\s*["'](?:open|xdg-open)["']\s*,\s*["']?(?:https?:|file:|-\w*a\b)"#,
    ""
);
pattern!(OPEN_LOCATION, r"\bopen location\b|\bopenLocation\b", "i");
pattern!(
    BRINGS_TO_FRONT,
    r"\bactivate\b|\bmake new (?:window|document|tab)\b|\breopen\b|\bset frontmost\b|\bfrontmost\b[^\n;]*\bto true\b|\blaunch\b",
    "i"
);
pattern!(START_PROCESS, r"\bStart-Process\b|\bstart\s+", "i");
pattern!(WEB_ADDRESS, r"\bhttps?:\/\/", "i");

fn hit(pattern: &Regex, text: &str) -> bool {
    pattern.find(text).is_some()
}

#[derive(Default)]
struct Command {
    words: Vec<String>,
    stdin: String,
}

struct Heredoc {
    delimiter: String,
    strip: bool,
    owner: usize,
}

fn split_commands(source: &str) -> Vec<Command> {
    let source: Vec<char> = source.chars().collect();
    let at = |index: usize| source.get(index).copied();
    let position = |ch: char, from: usize| {
        source
            .get(from..)
            .and_then(|rest| rest.iter().position(|found| *found == ch))
            .map(|found| from + found)
    };
    let mut made = vec![Command::default()];
    let mut kept: Vec<usize> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut pending: Vec<Heredoc> = Vec::new();
    fn end_word(made: &mut [Command], word: &mut String, in_word: &mut bool) {
        let taken = std::mem::take(word);
        if std::mem::take(in_word) {
            made.last_mut()
                .expect("a command is open")
                .words
                .push(taken);
        }
    }
    fn end_command(
        made: &mut Vec<Command>,
        kept: &mut Vec<usize>,
        word: &mut String,
        in_word: &mut bool,
    ) {
        end_word(made, word, in_word);
        let current = made.last().expect("a command is open");
        if !current.words.is_empty() || !current.stdin.is_empty() {
            kept.push(made.len() - 1);
        }
        made.push(Command::default());
    }
    let mut i = 0;
    while i < source.len() {
        let ch = source[i];
        match ch {
            '\'' => {
                let stop = position('\'', i + 1).unwrap_or(source.len());
                word.extend(source.get(i + 1..stop).unwrap_or_default());
                in_word = true;
                i = stop + 1;
            }
            '"' => {
                i += 1;
                in_word = true;
                while i < source.len() && source[i] != '"' {
                    if source[i] == '\\' && i + 1 < source.len() {
                        i += 1;
                    }
                    word.push(source[i]);
                    i += 1;
                }
                i += 1;
            }
            '\\' => {
                if at(i + 1) == Some('\n') {
                    i += 2;
                } else {
                    word.extend(at(i + 1));
                    in_word = true;
                    i += 2;
                }
            }
            ' ' | '\t' | '\r' => {
                end_word(&mut made, &mut word, &mut in_word);
                i += 1;
            }
            '\n' => {
                end_command(&mut made, &mut kept, &mut word, &mut in_word);
                i += 1;
                for heredoc in pending.drain(..) {
                    let mut lines: Vec<String> = Vec::new();
                    while i < source.len() {
                        let end = position('\n', i).unwrap_or(source.len());
                        let line: String = source[i..end].iter().collect();
                        i = end + 1;
                        let shown = if heredoc.strip {
                            line.trim_start_matches('\t')
                        } else {
                            &line
                        };
                        if shown.trim_end_matches(is_js_space) == heredoc.delimiter {
                            break;
                        }
                        lines.push(line);
                    }
                    let owner = &mut made[heredoc.owner];
                    owner.stdin.push_str(&lines.join("\n"));
                    owner.stdin.push('\n');
                }
            }
            '#' if !in_word => {
                while i < source.len() && source[i] != '\n' {
                    i += 1;
                }
            }
            '<' if at(i + 1) == Some('<') && at(i + 2) != Some('<') => {
                let strip = at(i + 2) == Some('-');
                i += if strip { 3 } else { 2 };
                while matches!(at(i), Some(' ' | '\t')) {
                    i += 1;
                }
                let mut delimiter = String::new();
                while let Some(next) = at(i) {
                    if is_js_space(next) || matches!(next, ';' | '&' | '|' | '(' | ')' | '<' | '>')
                    {
                        break;
                    }
                    if !matches!(next, '\'' | '"' | '\\') {
                        delimiter.push(next);
                    }
                    i += 1;
                }
                end_word(&mut made, &mut word, &mut in_word);
                if !delimiter.is_empty() {
                    pending.push(Heredoc {
                        delimiter,
                        strip,
                        owner: made.len() - 1,
                    });
                }
            }
            ';' | '&' | '|' | '(' | ')' | '`' => {
                end_command(&mut made, &mut kept, &mut word, &mut in_word);
                i += 1;
            }
            _ => {
                word.push(ch);
                in_word = true;
                i += 1;
            }
        }
    }
    end_command(&mut made, &mut kept, &mut word, &mut in_word);
    let mut made: Vec<Option<Command>> = made.into_iter().map(Some).collect();
    kept.into_iter()
        .filter_map(|index| made[index].take())
        .collect()
}

fn base_name(word: &str) -> String {
    let path = word.replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or(&path);
    let end = EXECUTABLE_SUFFIX
        .find(name)
        .map_or(name.len(), |suffix| suffix.start());
    name[..end].to_lowercase()
}

fn after(words: &[String], count: usize) -> &[String] {
    words.get(count..).unwrap_or_default()
}

fn strip_prefix(words: &[String]) -> &[String] {
    let mut rest = words;
    loop {
        let Some(first) = rest.first() else {
            return rest;
        };
        let name = base_name(first);
        if hit(&ASSIGNMENT, first) || hit(&REDIRECTION, first) {
            rest = after(rest, if hit(&BARE_REDIRECTION, first) { 2 } else { 1 });
        } else if name == "timeout" || name == "gtimeout" {
            rest = after(rest, 1);
            while let Some(flag) = rest.first().filter(|flag| flag.starts_with('-')) {
                let takes_value = TIMEOUT_VALUE_FLAGS.contains(&flag.as_str());
                rest = after(rest, if takes_value { 2 } else { 1 });
            }
            if rest
                .first()
                .is_some_and(|word| hit(&TIMEOUT_DURATION, word))
            {
                rest = after(rest, 1);
            }
        } else if WRAPPERS.contains(&name.as_str()) || name == "doas" {
            rest = after(rest, 1);
            while let Some(flag) = rest
                .first()
                .filter(|flag| flag.starts_with('-') || hit(&ASSIGNMENT, flag))
            {
                let takes_value = WRAPPER_VALUE_FLAGS.contains(&flag.as_str()) && name != "env";
                rest = after(rest, if takes_value { 2 } else { 1 });
            }
        } else {
            return rest;
        }
    }
}

fn open_targets_browser(args: &[String]) -> bool {
    let (mut page_is_not_shown, mut names_browser, mut page_file, mut url) =
        (false, false, false, false);
    for (index, arg) in args.iter().enumerate() {
        if arg == "--args" {
            break;
        }
        url |= hit(&URL_ARGUMENT, arg);
        page_file |= hit(&PAGE_FILE, arg);
        let app = if hit(&APP_FLAG, arg) {
            args.get(index + 1).map(String::as_str)
        } else {
            APP_OPTION
                .find(arg)
                .and_then(|found| found.group(1))
                .map(|named| &arg[named])
        };
        if let Some(app) = app {
            if hit(&BROWSER_APP, app) || hit(&BROWSER_BUNDLE, app) {
                names_browser = true;
            } else {
                page_is_not_shown = true;
            }
        }
        page_is_not_shown |= hit(&NOT_SHOWN_FLAG, arg);
    }
    names_browser || url || (page_file && !page_is_not_shown)
}

fn script_opens_browser(text: &str) -> bool {
    hit(&WEBBROWSER_MODULE, text)
        || hit(&HEADED_OPTION, text)
        || (hit(&BROWSER_APP_BUNDLE, text) && !hit(&HEADLESS_TEXT, text))
        || hit(&QUOTED_OPEN, text)
        || hit(&LISTED_OPEN, text)
}

fn osascript_drives_browser(text: &str) -> bool {
    hit(&OPEN_LOCATION, text)
        || (hit(&BRINGS_TO_FRONT, text) && (hit(&BROWSER_APP, text) || hit(&BROWSER_BUNDLE, text)))
}

fn powershell_opens_browser(text: &str) -> bool {
    hit(&START_PROCESS, text) && (hit(&BROWSER_APP, text) || hit(&WEB_ADDRESS, text))
}

fn runner_opens_browser(words: &[String]) -> bool {
    let tools: Vec<String> = words.iter().map(|word| base_name(word)).collect();
    let names = |tool: &str| tools.iter().any(|name| name == tool);
    let playwright = names("playwright");
    if !playwright && !names("agent-browser") && !names("puppeteer") {
        return false;
    }
    words.iter().any(|word| word == "--headed")
        || (playwright
            && words.iter().any(|word| {
                matches!(
                    word.as_str(),
                    "open" | "codegen" | "show-trace" | "show-report"
                )
            }))
}

fn command_verdict(command: &Command, depth: usize) -> bool {
    let words = strip_prefix(&command.words);
    let Some((first, args)) = words.split_first() else {
        return false;
    };
    let name = base_name(first);
    let any = |pattern: &Regex| args.iter().any(|arg| hit(pattern, arg));
    let names_page = |args: &[String]| {
        args.iter()
            .any(|arg| hit(&URL_ARGUMENT, arg) || hit(&PAGE_FILE, arg))
    };
    let arg_text = || format!("{}\n{}", args.join(" "), command.stdin);
    match name.as_str() {
        "eval" => {
            depth < MAX_DEPTH && {
                text_verdict(&args.join(" "), depth + 1)
                    || (!command.stdin.is_empty() && text_verdict(&command.stdin, depth + 1))
            }
        }
        shell if SHELLS.contains(&shell) => {
            if depth >= MAX_DEPTH {
                return false;
            }
            let script = args
                .iter()
                .position(|arg| hit(&INLINE_FLAG, arg))
                .and_then(|flag| args.get(flag + 1));
            script.is_some_and(|script| text_verdict(script, depth + 1))
                || (!command.stdin.is_empty() && text_verdict(&command.stdin, depth + 1))
        }
        "cmd" => {
            depth < MAX_DEPTH
                && args
                    .iter()
                    .position(|arg| hit(&CMD_FLAG, arg))
                    .is_some_and(|flag| text_verdict(&args[flag + 1..].join(" "), depth + 1))
        }
        "open" => {
            !any(&BACKGROUND_FLAG)
                && open_targets_browser(args)
                && (!any(&HEADLESS_FLAG) || any(&URL_ARGUMENT))
        }
        "xdg-open" | "gnome-open" | "kde-open" | "kde-open5" | "wslview" => names_page(args),
        "gio" => args.first().is_some_and(|verb| verb == "open") && names_page(&args[1..]),
        "sensible-browser" | "x-www-browser" | "www-browser" | "gnome-www-browser" => true,
        "start" => args
            .iter()
            .any(|arg| hit(&URL_ARGUMENT, arg) || hit(&BROWSER_APP, arg)),
        "explorer" => any(&URL_ARGUMENT),
        binary if hit(&BROWSER_BINARY, binary) => {
            !any(&HEADLESS_FLAG)
                && (args.is_empty() || !args.iter().all(|arg| hit(&INFO_FLAG, arg)))
        }
        "osascript" => osascript_drives_browser(&arg_text()),
        "pwsh" | "powershell" => {
            let text = arg_text();
            powershell_opens_browser(&text) || script_opens_browser(&text)
        }
        interpreter if hit(&INTERPRETERS, interpreter) => script_opens_browser(&arg_text()),
        runner
            if RUNNERS.contains(&runner)
                || matches!(runner, "playwright" | "agent-browser" | "puppeteer") =>
        {
            runner_opens_browser(words)
        }
        _ => false,
    }
}

fn text_verdict(source: &str, depth: usize) -> bool {
    split_commands(source)
        .iter()
        .any(|command| command_verdict(command, depth))
}

/// Whether a tool call must not run: only a shell command that opens a browser window on the desktop is refused.
pub fn opens_browser_window(tool_name: &str, input: &Value) -> bool {
    if !matches!(tool_name, "Bash" | "PowerShell" | "Monitor") {
        return false;
    }
    let Some(command) = input
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.trim_matches(is_js_space).is_empty())
    else {
        return false;
    };
    if tool_name == "PowerShell" {
        powershell_opens_browser(command) || script_opens_browser(command)
    } else {
        text_verdict(command, 0)
    }
}
