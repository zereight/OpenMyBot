//! The models Pi offers (`fetchPiModels` in server/drivers/pi-models.ts), asked of Pi itself and kept in
//! `providers/engine-models`, where the rest of the server reads them.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::channel;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use crate::sessions::now;
use crate::{engine, pi_app, stored};

const ANSWER_WAIT: Duration = Duration::from_secs(15);
const FRESH_MS: f64 = 6.0 * 60.0 * 60.0 * 1000.0;

static ASKING: Mutex<()> = Mutex::new(());

fn catalog(said: &Value, chosen: Option<String>) -> Value {
    let models = said["data"]["models"].as_array().into_iter().flatten();
    let options: Vec<Value> = models
        .filter_map(|model| {
            let (provider, id) = (model["provider"].as_str()?, model["id"].as_str()?);
            let mut option = json!({
                "id": format!("{provider}/{id}"),
                "label": model["name"].as_str().unwrap_or(id),
                "custom": true,
                "provider": provider,
            });
            if model["contextWindow"]
                .as_f64()
                .is_some_and(|size| size > 0.0)
            {
                option["contextWindow"] = model["contextWindow"].clone();
            }
            Some(option)
        })
        .collect();
    let first = options.first().map(|option| option["id"].clone());
    let default = chosen.map(Value::from).or(first);
    json!({ "default": default.unwrap_or_else(|| "".into()), "options": options })
}

fn ask(data: &Path, instance: &str, entry: &Value) -> Result<Value, String> {
    let environment: Vec<(String, String)> = entry["environment"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect();
    let agent_dir = engine::agent_dir(data, instance, &environment)?;
    let failed = |error: std::io::Error| format!("pi could not be asked for its models: {error}");
    let mut child = engine::command(pi_app::cli(entry), &environment, agent_dir.as_deref())
        .args(["--mode", "rpc", "--no-session"])
        .current_dir(data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(failed)?;
    let mut stdin = child.stdin.take().expect("stdin was piped");
    let stdout = child.stdout.take().expect("stdout was piped");
    let (tell, told) = channel();
    std::thread::spawn(move || {
        let lines = BufReader::new(stdout).lines().map_while(Result::ok);
        let mut frames = lines.filter_map(|line| serde_json::from_str::<Value>(&line).ok());
        let _ = tell.send(frames.find(|frame| frame["command"] == "get_available_models"));
    });
    let sent = stdin.write_all(b"{\"id\":\"catalog\",\"type\":\"get_available_models\"}\n");
    let said = told.recv_timeout(ANSWER_WAIT).ok().flatten();
    engine::signal_group(child.id(), libc::SIGKILL);
    let _ = child.wait();
    sent.map_err(failed)?;
    let said = said.filter(|said| said["success"] == true);
    let said = said.ok_or("pi did not say which models it has")?;
    let chosen = agent_dir.and_then(|dir| {
        let settings = fs::read_to_string(dir.join("settings.json")).ok()?;
        let settings: Value = serde_json::from_str(&settings).ok()?;
        let (provider, model) = (&settings["defaultProvider"], &settings["defaultModel"]);
        Some(format!("{}/{}", provider.as_str()?, model.as_str()?))
    });
    Ok(catalog(&said, chosen))
}

fn read(data: &Path, instance: &str, entry: &Value) -> Result<(), String> {
    let file = pi_app::models_file(instance).ok_or("the engine's name cannot name a file")?;
    let mut list = ask(data, instance, entry)?;
    if list["options"].as_array().is_none_or(Vec::is_empty) {
        return Ok(());
    }
    list["checkedAt"] = now().into();
    engine::private_dir(&data.join("providers/engine-models"))
        .map_err(|error| error.to_string())?;
    stored::write(data, &file, &list.to_string()).map_err(|error| error.to_string())
}

pub fn refresh(data: &Path, instance: &str, entry: &Value) -> Result<(), String> {
    let _one = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
    read(data, instance, entry)
}

/// Asks when there is no list yet, and behind the answer when the list is old.
pub fn keep(data: &Path, instance: &str, entry: &Value) {
    let has = || pi_app::models(data, instance)["options"][0].is_object();
    let note = |done: Result<(), String>| {
        if let Err(why) = done {
            eprintln!("omb-server: {why}");
        }
    };
    if !has() {
        let _one = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
        if !has() {
            note(read(data, instance, entry));
        }
        return;
    }
    let saved = pi_app::models_file(instance).and_then(|file| stored::read(data, &file).ok()?);
    let saved: Value = serde_json::from_str(&saved.unwrap_or_default()).unwrap_or_default();
    if now() - saved["checkedAt"].as_f64().unwrap_or(0.0) < FRESH_MS {
        return;
    }
    let (data, instance, entry) = (data.to_owned(), instance.to_owned(), entry.clone());
    std::thread::spawn(move || {
        if let Ok(_one) = ASKING.try_lock() {
            note(read(&data, &instance, &entry));
        }
    });
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_missing_list_is_asked_of_pi_and_kept() {
        let data = std::env::temp_dir().join(format!("omb-models-{}", engine::uuid()));
        engine::private_dir(&data).unwrap();
        let person = data.join("person");
        engine::private_dir(&person).unwrap();
        let cli = data.join("pi");
        let script = r#"#!/bin/sh
read asked
echo '{"type":"extension_ui_request"}'
echo '{"type":"response","command":"get_available_models","success":true,"data":{"models":[{"provider":"a","id":"b/c","name":"C","contextWindow":9,"baseUrl":"x"},{"provider":"a","id":"d"}]}}'
sleep 60
"#;
        fs::write(&cli, script).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let entry =
            json!({ "config": { "cli": cli }, "environment": { "PI_CODING_AGENT_DIR": person } });
        keep(&data, "pi", &entry);
        let list = json!({ "default": "a/b/c", "options": [
            { "id": "a/b/c", "label": "C", "custom": true, "provider": "a", "contextWindow": 9 },
            { "id": "a/d", "label": "d", "custom": true, "provider": "a" },
        ] });
        assert_eq!(pi_app::models(&data, "pi"), list);

        fs::write(&cli, "#!/bin/sh\n").unwrap();
        assert!(refresh(&data, "pi", &entry).is_err());
        assert_eq!(pi_app::models(&data, "pi"), list);
        fs::remove_dir_all(data).unwrap();
    }
}
