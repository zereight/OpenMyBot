use std::env;
use std::io::{self, Read, Write};
use std::process::exit;
use std::thread;

use omb_gate::hook::{
    MAX_INPUT_BYTES, budget, event_name, hook_output, loopback_address, post, read_token,
    request_body, request_budget, response_body,
};

const STACK_BYTES: usize = 64 << 20;

fn answer() -> Option<String> {
    let budget = budget(env::var("OMB_HOOK_TIMEOUT_MS").ok().as_deref());
    thread::spawn(move || {
        thread::sleep(budget);
        exit(0);
    });
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut input)
        .ok()?;
    if input.len() > MAX_INPUT_BYTES {
        return None;
    }
    let payload = String::from_utf8_lossy(&input);
    if payload.len() > MAX_INPUT_BYTES {
        return None;
    }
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

fn main() {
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
