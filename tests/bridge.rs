//! The browser token bridge over real loopback TCP: it serves its landing page, rejects
//! a token without the right secret, and hands a valid one to the UI.

use std::time::{Duration, Instant};

use mae::bridge::{Bridge, BridgeMsg};

/// The per-session secret is embedded in the bookmarklet as `S='<secret>'`.
fn secret_of(b: &Bridge) -> String {
    let mark = b.bookmarklet();
    let after = mark.split("S='").nth(1).expect("bookmarklet has the secret");
    after.split('\'').next().expect("secret is quoted").to_string()
}

fn client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().expect("client")
}

#[test]
fn landing_page_is_served() {
    let b = Bridge::start(Duration::from_secs(30)).expect("start");
    let body = client().get(b.landing_url()).send().expect("get").text().expect("text");
    assert!(body.contains("javascript:"), "has a bookmarklet");
    assert!(body.contains("127.0.0.1"), "posts to loopback");
    assert!(body.contains("Graph API Explorer"), "explains where to get a token");
    assert!(b.bookmarklet().contains(&b.port.to_string()), "bookmarklet targets our port");
}

#[test]
fn wrong_secret_is_rejected() {
    let b = Bridge::start(Duration::from_secs(30)).expect("start");
    let url = format!("http://127.0.0.1:{}/token?s=not-the-secret", b.port);
    let resp = client().post(url).body("EAABtoken1234567890abcdef").send().expect("post");
    assert_eq!(resp.status().as_u16(), 403);
    assert!(b.poll().is_none(), "nothing reaches the editor");
}

#[test]
fn valid_token_reaches_the_editor() {
    let b = Bridge::start(Duration::from_secs(30)).expect("start");
    let token = "EAABsomeMetaAccessToken1234567890";
    let url = format!("http://127.0.0.1:{}/token?s={}", b.port, secret_of(&b));
    let resp = client().post(url).header("Content-Type", "text/plain").body(token).send().expect("post");
    assert_eq!(resp.status().as_u16(), 200);

    // The listener sends the token just after answering; wait briefly for it.
    let deadline = Instant::now() + Duration::from_secs(3);
    let got = loop {
        if let Some(BridgeMsg::Token(t)) = b.poll() {
            break Some(t);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(got.as_deref(), Some(token));
}
