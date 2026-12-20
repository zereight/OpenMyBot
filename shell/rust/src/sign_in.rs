use serde_json::{Value, json};
use wry::cookie::Cookie;

const HOST: &str = "127.0.0.1";

pub fn held_for_server(cookies: Vec<Cookie<'static>>) -> Vec<Cookie<'static>> {
    cookies
        .into_iter()
        .filter(|cookie| cookie.domain() == Some(HOST))
        .collect()
}

pub fn session_cookie(origin: &str, held: &[Cookie<'static>]) -> Result<Cookie<'static>, String> {
    let pairing = post(origin, "/api/auth/pairing", &json!({}), "")?;
    let body: Value = pairing
        .into_string()
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or("the server answered the pairing request with something that is not JSON")?;
    let code = body["code"]
        .as_str()
        .ok_or("the server answered without a pairing code")?;
    let sent = held
        .iter()
        .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
        .collect::<Vec<_>>()
        .join("; ");
    let paired = post(
        origin,
        "/api/auth/pair",
        &json!({ "code": code, "cookie": true, "label": "OpenMyBot" }),
        &sent,
    )?;
    let header = paired
        .header("set-cookie")
        .ok_or("the server paired without a session cookie")?;
    let mut cookie =
        Cookie::parse(header.to_owned()).map_err(|error| format!("session cookie: {error}"))?;
    cookie.set_domain(HOST);
    Ok(cookie)
}

fn post(origin: &str, path: &str, body: &Value, cookies: &str) -> Result<ureq::Response, String> {
    let mut request =
        ureq::post(&format!("{origin}{path}")).set("content-type", "application/json");
    if !cookies.is_empty() {
        request = request.set("cookie", cookies);
    }
    request
        .send_string(&body.to_string())
        .map_err(|error| format!("POST {path}: {error}"))
}
