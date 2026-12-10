//! "Log in with Facebook" against local mocks: the listener takes Meta's answer only with
//! its own state; a login code becomes a 60-day token through PKCE plus the login server
//! (the code and verifier never reach the server); the server redeems the code when Meta
//! refuses the PKCE exchange; and a short token is kept when the server is down.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mae::bridge::{Bridge, BridgeMsg};
use mae::login::{self, LoginConfig, Pkce};

fn client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().expect("client")
}

fn wait_msg(b: &Bridge) -> Option<BridgeMsg> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(m) = b.poll() {
            return Some(m);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn callback_with_a_foreign_state_is_refused() {
    let b = Bridge::start(Duration::from_secs(30)).expect("start");
    let url = format!("http://127.0.0.1:{}/callback?code=AQBcode123&state={}.{}", b.port, b.port, "0".repeat(32));
    let resp = client().get(url).send().expect("get");
    assert_eq!(resp.status().as_u16(), 403);
    std::thread::sleep(Duration::from_millis(200));
    assert!(b.poll().is_none(), "nothing reaches the editor");
}

#[test]
fn callback_hands_the_code_to_the_editor() {
    let b = Bridge::start(Duration::from_secs(30)).expect("start");
    let url = format!("http://127.0.0.1:{}/callback?code=AQB%2Dcode_123&state={}", b.port, b.oauth_state());
    let resp = client().get(url).send().expect("get");
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.text().expect("text").contains("logged in"));
    match wait_msg(&b) {
        Some(BridgeMsg::Code(c)) => assert_eq!(c, "AQB-code_123"),
        _ => panic!("the code did not reach the editor"),
    }
}

#[test]
fn callback_reports_a_cancelled_login() {
    let b = Bridge::start(Duration::from_secs(30)).expect("start");
    let url = format!(
        "http://127.0.0.1:{}/callback?error=access_denied&error_reason=user_denied&error_description=Permissions+error&state={}",
        b.port,
        b.oauth_state()
    );
    assert_eq!(client().get(url).send().expect("get").status().as_u16(), 200);
    match wait_msg(&b) {
        Some(BridgeMsg::LoginFailed(why)) => assert_eq!(why, "Permissions error"),
        _ => panic!("the failure did not reach the editor"),
    }
}

/// A fake Meta token endpoint and login server on one port. `pkce_ok` decides whether
/// Meta accepts the PKCE exchange (verifier, no secret). Records (path, body).
struct Mock {
    base: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

fn mock(pkce_ok: bool) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("").split('?').next().unwrap_or("").to_string();
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).is_err() || h == "\r\n" || h.is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            let _ = reader.read_exact(&mut body);
            let body = String::from_utf8_lossy(&body).into_owned();
            seen2.lock().expect("lock").push((path.clone(), body.clone()));
            let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            let has = |k: &str| form.contains_key(k);
            let (status, text) = match path.as_str() {
                "/v26.0/oauth/access_token" if form.get("grant_type").map(String::as_str) == Some("fb_exchange_token") => {
                    (200, r#"{"access_token":"EAAlong_from_secret","token_type":"bearer","expires_in":5183944}"#)
                }
                "/v26.0/oauth/access_token" if has("code_verifier") && !has("client_secret") => {
                    if pkce_ok {
                        (200, r#"{"access_token":"EAAshort_pkce","token_type":"bearer","expires_in":5400,"id_token":"x.y.z"}"#)
                    } else {
                        (400, r#"{"error":{"message":"Invalid code verifier","type":"OAuthException","code":100}}"#)
                    }
                }
                "/v26.0/oauth/access_token" => (200, r#"{"access_token":"EAAshort_secret","expires_in":5400}"#),
                "/extend" => (200, r#"{"access_token":"EAAlong_from_server","expires_in":5183944}"#),
                "/exchange" => (200, r#"{"access_token":"EAAlong_from_exchange","expires_in":5183944}"#),
                _ => (404, r#"{"error":"not found"}"#),
            };
            let reason = if status == 200 { "OK" } else { "Bad Request" };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = stream.flush();
        }
    });
    Mock { base, seen }
}

fn cfg(base: &str) -> LoginConfig {
    LoginConfig {
        app_id: "123".into(),
        config_id: String::new(),
        redirect_uri: "https://login.example/callback".into(),
        server: Some(base.to_string()),
        own_secret_name: None,
        api_version: "v26.0".into(),
        graph_base: base.to_string(),
        dialog_base: "https://www.facebook.com".into(),
        pkce: true,
    }
}

#[test]
fn pkce_login_then_the_server_extends_it() {
    let m = mock(true);
    let pkce = Pkce::new().expect("pkce");
    let t = login::finish(&cfg(&m.base), "AQBcode", &pkce).expect("finish");
    assert_eq!(t.token, "EAAlong_from_server");
    assert!(t.is_long_lived() && t.note.is_none());
    let seen = m.seen.lock().expect("lock");
    // The code went to Meta with the verifier and no secret...
    assert_eq!(seen[0].0, "/v26.0/oauth/access_token");
    assert!(seen[0].1.contains(&format!("code_verifier={}", pkce.verifier)));
    assert!(!seen[0].1.contains("client_secret"));
    // ...and only the short token went to the login server.
    assert_eq!(seen[1].0, "/extend");
    assert!(seen[1].1.contains("EAAshort_pkce"));
    assert!(!seen[1].1.contains("AQBcode") && !seen[1].1.contains(&pkce.verifier));
}

#[test]
fn the_server_redeems_the_code_when_meta_refuses_pkce() {
    let m = mock(false);
    let pkce = Pkce::new().expect("pkce");
    let t = login::finish(&cfg(&m.base), "AQBcode", &pkce).expect("finish");
    assert_eq!(t.token, "EAAlong_from_exchange");
    let seen = m.seen.lock().expect("lock");
    let (path, body) = seen.last().expect("a request");
    assert_eq!(path, "/exchange");
    let body: serde_json::Value = serde_json::from_str(body).expect("json");
    assert_eq!(body["code"], "AQBcode");
    assert_eq!(body["code_verifier"], pkce.verifier.as_str());
    assert_eq!(body["redirect_uri"], "https://login.example/callback");
}

#[test]
fn a_short_token_is_kept_when_the_server_is_down() {
    let m = mock(true);
    // A port nobody listens on.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        format!("http://{}", l.local_addr().expect("addr"))
    };
    let c = LoginConfig { server: Some(dead), ..cfg(&m.base) };
    let t = login::finish(&c, "AQBcode", &Pkce::new().expect("pkce")).expect("finish");
    assert_eq!(t.token, "EAAshort_pkce");
    assert!(t.note.as_deref().unwrap_or_default().contains("lasts about 2 h"), "{:?}", t.note);
}

#[test]
fn your_own_app_secret_extends_on_this_pc() {
    let m = mock(true);
    let t = login::extend_with_secret(&cfg(&m.base), "EAAshort", "s3cr3t-value").expect("extend");
    assert_eq!(t.token, "EAAlong_from_secret");
    let seen = m.seen.lock().expect("lock");
    assert!(seen[0].1.contains("client_secret=s3cr3t-value"));
    assert!(seen[0].1.contains("grant_type=fb_exchange_token"));
}
