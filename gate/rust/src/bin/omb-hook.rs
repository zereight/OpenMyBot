use std::env;
use std::io::{self, Read, Write};
use std::process::exit;
use std::thread;

use omb_gate::guard::{
    denial_output, freehand_guard_refusal, rules_arg, tool_guard_denial, unreadable_payload,
};
use omb_gate::hook::{
    MAX_INPUT_BYTES, budget, event_name, hook_output, loopback_address, post, read_token,
    request_body, request_budget, response_body,
};

const STACK_BYTES: usize = 64 << 20;

fn read_input() -> Option<String> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut input)
        .ok()?;
    let payload = String::from_utf8_lossy(&input);
    (payload.len() <= MAX_INPUT_BYTES).then(|| payload.into_owned())
}

fn answer() -> Option<String> {
    let budget = budget(env::var("OMB_HOOK_TIMEOUT_MS").ok().as_deref());
    thread::spawn(move || {
        thread::sleep(budget);
        exit(0);
    });
    let payload = read_input()?;
    let event = event_name(&payload)?;
    let address = loopback_address(&env::var("OMB_HOOK_URL").ok()?)?;
    let token = read_token(&env::var("OMB_HOOK_TOKEN_FILE").ok()?)?;
    let response = post(
        address,
        &token,
        &request_body(&event, &payload),
        request_budget(budget),
    )?;
    hook_output(&event, &response_body(&response)?)
}

fn forward() -> ! {
    std::panic::set_hook(Box::new(|_| exit(0)));
    let work = thread::Builder::new().stack_size(STACK_BYTES).spawn(|| {
        if let Some(output) = answer() {
            let mut stdout = io::stdout().lock();
            let _ = stdout
                .write_all(output.as_bytes())
                .and_then(|()| stdout.flush());
        }
    });
    if let Ok(work) = work {
        let _ = work.join();
    }
    exit(0);
}

fn deny(reason: &str) -> ! {
    let mut stdout = io::stdout().lock();
    let _ = stdout
        .write_all(denial_output(reason).as_bytes())
        .and_then(|()| stdout.flush());
    exit(0);
}

fn refuse(reason: &str) -> ! {
    let _ = io::stderr().lock().write_all(reason.as_bytes());
    exit(1);
}

fn guard(
    args: Vec<String>,
    blocked: fn(Option<&str>, Option<&str>) -> Option<String>,
    block: fn(&str) -> !,
) -> ! {
    std::panic::set_hook(Box::new(move |_| block(&unreadable_payload())));
    let reason = thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || blocked(read_input().as_deref(), rules_arg(&args)))
        .map_err(drop)
        .and_then(|work| work.join().map_err(drop));
    match reason {
        Ok(None) => exit(0),
        Ok(Some(reason)) => block(&reason),
        Err(()) => block(&unreadable_payload()),
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("tool-guard") => guard(args, tool_guard_denial, deny),
        Some("freehand-guard") => guard(args, freehand_guard_refusal, refuse),
        None => forward(),
        Some(other) => {
            let _ = writeln!(io::stderr().lock(), "omb-hook: unknown command {other:?}");
            exit(2);
        }
    }
}
