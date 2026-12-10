//! A one-shot localhost helper that brings a Meta access token in from the browser,
//! so the user does not have to copy and paste it.
//!
//! The editor starts a tiny HTTP listener on `127.0.0.1` (a random port) and opens a
//! small page it serves itself. That page carries a *bookmarklet* the user drags to
//! their bookmarks bar. On the Graph API Explorer (or the Access Token Debugger), one
//! click on the bookmark reads the token the user just generated and posts it straight
//! back to this listener. The listener checks a one-time secret, hands the token to the
//! UI, and shuts down.
//!
//! Only loopback is used, nothing is reachable from another machine, and a random page
//! cannot inject a token because it does not know the secret the editor put in the
//! bookmarklet. The listener runs only while the user is on the Connect screen, and the
//! token travels in the request body, never in a URL or a log.
//!
//! The same listener receives "Log in with Facebook" (see `login`): Meta's answer comes
//! back to `GET /callback?code=…&state=<port>.<secret>`, forwarded by the login server's
//! page, and only that exact `state` is accepted.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Where the user generates a token.
pub const EXPLORER_URL: &str = "https://developers.facebook.com/tools/explorer/";
/// Extends a short-lived token to about 60 days.
pub const DEBUGGER_URL: &str = "https://developers.facebook.com/tools/debug/accesstoken/";

/// What the listener thread reports back to the UI.
pub enum BridgeMsg {
    /// A token arrived from the browser.
    Token(String),
    /// "Log in with Facebook" came back with a login code (see `login`).
    Code(String),
    /// "Log in with Facebook" came back with an error (cancelled, not allowed...).
    LoginFailed(String),
    /// Nobody connected before the deadline.
    TimedOut,
}

/// A running localhost listener waiting for one token. Dropping it stops the thread.
pub struct Bridge {
    pub port: u16,
    secret: String,
    rx: Receiver<BridgeMsg>,
    stop: Arc<AtomicBool>,
    pub started: Instant,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Bridge {
    /// Bind a loopback port and start serving. `timeout` is how long to wait for a token.
    pub fn start(timeout: Duration) -> std::io::Result<Bridge> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let secret = random_secret();
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (stop_thread, secret_thread) = (stop.clone(), secret.clone());
        std::thread::Builder::new()
            .name("token-bridge".into())
            .spawn(move || serve(&listener, &secret_thread, &tx, &stop_thread, timeout))?;
        Ok(Bridge { port, secret, rx, stop, started: Instant::now() })
    }

    /// A token or a timeout, if one is waiting. Does not block.
    pub fn poll(&self) -> Option<BridgeMsg> {
        self.rx.try_recv().ok()
    }

    /// The page the editor opens in the browser.
    pub fn landing_url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// The bookmarklet source, for the "copy" button in the editor.
    pub fn bookmarklet(&self) -> String {
        bookmarklet(self.port, &self.secret)
    }

    /// The OAuth `state` for a login that comes back through this listener:
    /// "<port>.<secret>". The login server's page reads the port from it to forward
    /// Meta's answer here; the listener accepts only this exact value.
    pub fn oauth_state(&self) -> String {
        format!("{}.{}", self.port, self.secret)
    }
}

/// A 128-bit hex nonce. `RandomState` is seeded by the OS for hash-flooding resistance,
/// which is random enough for a one-time loopback secret, and needs no extra crate.
fn random_secret() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut s = String::with_capacity(32);
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_usize(&i as *const u64 as usize);
        s.push_str(&format!("{:016x}", h.finish()));
    }
    s
}

/// Accept connections until a token arrives, the deadline passes, or the editor stops us.
fn serve(listener: &TcpListener, secret: &str, tx: &Sender<BridgeMsg>, stop: &AtomicBool, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if Instant::now() >= deadline {
            let _ = tx.send(BridgeMsg::TimedOut);
            return;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if handle(stream, secret, tx) {
                    // The token was received and acknowledged; stop listening.
                    return;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(60)),
        }
    }
}

/// Serve one request. Returns true when a valid token was received (serving should stop).
fn handle(mut stream: TcpStream, secret: &str, tx: &Sender<BridgeMsg>) -> bool {
    if stream.set_nonblocking(false).is_err() {
        return false;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let Some((method, path, body)) = read_request(&mut stream) else {
        respond(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", b"bad request");
        return false;
    };
    let route = path.split('?').next().unwrap_or("");
    match (method.as_str(), route) {
        ("OPTIONS", _) => {
            respond(&mut stream, "204 No Content", "text/plain", b"");
            false
        }
        ("GET", "/") => {
            let page = landing_html(port_of(&stream), secret);
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", page.as_bytes());
            false
        }
        ("GET", "/favicon.ico") => {
            respond(&mut stream, "204 No Content", "image/x-icon", b"");
            false
        }
        ("POST", "/token") => {
            if query_secret(&path).as_deref() != Some(secret) {
                respond(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", b"wrong or missing secret");
                return false;
            }
            let token = body.trim().to_string();
            if !looks_like_token(&token) {
                respond(&mut stream, "422 Unprocessable Entity", "text/plain; charset=utf-8", b"that does not look like a Meta token (EAA...)");
                return false;
            }
            respond(&mut stream, "200 OK", "text/plain; charset=utf-8", b"ok");
            tx.send(BridgeMsg::Token(token)).is_ok()
        }
        ("GET", "/callback") => {
            // Meta's answer to "Log in with Facebook", forwarded by the login server's page.
            let q = query_pairs(&path);
            let expected = format!("{}.{secret}", port_of(&stream));
            if q.get("state") != Some(&expected) {
                let page = result_page("This login did not start here", "Go back to Offline Ads Editor and press \u{201c}Log in with Facebook\u{201d} again.");
                respond(&mut stream, "403 Forbidden", "text/html; charset=utf-8", page.as_bytes());
                return false;
            }
            if let Some(code) = q.get("code").filter(|c| !c.is_empty() && c.len() <= 2000) {
                let page = result_page("You're logged in", "Go back to Offline Ads Editor: it is finishing the connection. You can close this tab.");
                respond(&mut stream, "200 OK", "text/html; charset=utf-8", page.as_bytes());
                return tx.send(BridgeMsg::Code(code.clone())).is_ok();
            }
            let why = ["error_description", "error_reason", "error"]
                .iter()
                .find_map(|k| q.get(*k).filter(|v| !v.is_empty()))
                .cloned()
                .unwrap_or_else(|| "Meta sent no login code".into());
            let page = result_page("The login did not finish", &format!("Meta said: {why}. Go back to the editor to try again."));
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", page.as_bytes());
            tx.send(BridgeMsg::LoginFailed(why)).is_ok()
        }
        _ => {
            respond(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"not found");
            false
        }
    }
}

/// The port this connection came in on (for building the landing page's own links).
fn port_of(stream: &TcpStream) -> u16 {
    stream.local_addr().map(|a| a.port()).unwrap_or(0)
}

/// Read the request line, headers and (for POST) the body. Caps sizes so a stray
/// connection cannot make us read forever.
fn read_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        let n = reader.read_line(&mut header).ok()?;
        if n == 0 || header == "\r\n" || header == "\n" {
            break;
        }
        if header.len() > 8192 {
            return None;
        }
        if let Some(v) = header.split_once(':')
            && v.0.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.1.trim().parse().unwrap_or(0).min(64 * 1024);
        }
    }

    let mut body = String::new();
    if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf).ok()?;
        body = String::from_utf8_lossy(&buf).into_owned();
    }
    Some((method, path, body))
}

/// The request path's query string, decoded.
fn query_pairs(path: &str) -> std::collections::HashMap<String, String> {
    let q = path.split_once('?').map(|(_, q)| q).unwrap_or_default();
    url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()
}

/// The small page the browser shows after the login comes back.
fn result_page(title: &str, message: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Offline Ads Editor</title>\
         <style>:root{{color-scheme:light dark}}body{{margin:0;font:16px/1.55 -apple-system,Segoe UI,Roboto,sans-serif;background:#f4f6fb;color:#1c1e21;padding:48px 16px}}\
         @media(prefers-color-scheme:dark){{body{{background:#17181c;color:#e6e7eb}}main{{background:#212228!important;border-color:#33353c!important}}}}\
         main{{max-width:520px;margin:0 auto;background:#fff;border:1px solid #e3e6ea;border-radius:12px;padding:24px}}\
         h1{{font-size:20px;margin:0 0 8px}}p{{margin:0;color:#65676b}}</style></head>\
         <body><main><h1>{}</h1><p>{}</p></main></body></html>",
        html_escape(title),
        html_escape(message)
    )
}

/// Pull the `s=` value out of the request path's query string.
fn query_secret(path: &str) -> Option<String> {
    let q = path.split_once('?')?.1;
    q.split('&').find_map(|p| p.strip_prefix("s=")).map(str::to_string)
}

/// A Meta token is a longish string with no spaces; user tokens start with `EAA`.
fn looks_like_token(t: &str) -> bool {
    t.len() >= 20 && t.len() <= 1000 && !t.chars().any(char::is_whitespace)
}

/// Write a response with permissive CORS so the bookmarklet (running on
/// developers.facebook.com) may post to us and read the "ok" back. The response never
/// carries anything secret.
fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: content-type\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

/// The bookmarklet: find the longest `EAA...` token on the page (an input value, or the
/// page text as a fallback) and post it to this editor. Kept on one line, as a bookmark
/// URL must be.
pub fn bookmarklet(port: u16, secret: &str) -> String {
    format!(
        "javascript:(function(){{try{{var P='{port}',S='{secret}';\
         var re=/EAA[0-9A-Za-z_-]{{20,}}/;var t=null;\
         var els=document.querySelectorAll('input,textarea');\
         for(var i=0;i<els.length;i++){{var m=(els[i].value||'').match(re);\
         if(m&&(!t||m[0].length>t.length))t=m[0];}}\
         if(!t){{var a=(document.body.innerText||'').match(new RegExp(re.source,'g'));\
         if(a){{a.sort(function(x,y){{return y.length-x.length;}});t=a[0];}}}}\
         if(!t){{alert('Offline Meta Editor: no Meta token (EAA...) found on this page. Generate one first, then click here.');return;}}\
         fetch('http://127.0.0.1:'+P+'/token?s='+S,{{method:'POST',headers:{{'Content-Type':'text/plain'}},body:t}})\
         .then(function(r){{if(!r.ok)throw 0;return r.text();}})\
         .then(function(){{var d=document.createElement('div');\
         d.textContent='\\u2713 Token sent to Offline Meta Editor \\u2014 you can close this tab';\
         d.style.cssText='position:fixed;z-index:2147483647;top:16px;right:16px;background:#1b74e4;color:#fff;padding:12px 16px;border-radius:8px;font:14px -apple-system,Segoe UI,sans-serif;box-shadow:0 2px 10px rgba(0,0,0,.35)';\
         document.body.appendChild(d);setTimeout(function(){{d.remove();}},5000);}})\
         .catch(function(){{alert('Offline Meta Editor: could not reach the editor. Open its Connect screen and press \"Connect via your browser\" first.');}});\
         }}catch(e){{alert('Offline Meta Editor: '+e);}}}})()"
    )
}

/// HTML-escape for putting a string inside a double-quoted attribute or element text.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The page the editor opens in the browser: the draggable bookmarklet, step-by-step
/// instructions, and a paste box as a fallback.
pub fn landing_html(port: u16, secret: &str) -> String {
    let mark = html_escape(&bookmarklet(port, secret));
    TEMPLATE
        .replace("__MARK__", &mark)
        .replace("__PORT__", &port.to_string())
        .replace("__SECRET__", secret)
        .replace("__EXPLORER__", EXPLORER_URL)
        .replace("__DEBUGGER__", DEBUGGER_URL)
}

const TEMPLATE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Connect Offline Meta Editor</title>
<style>
:root{color-scheme:light dark}
body{margin:0;font:16px/1.55 -apple-system,Segoe UI,Roboto,sans-serif;background:#f4f6fb;color:#1c1e21;padding:24px}
@media(prefers-color-scheme:dark){body{background:#17181c;color:#e6e7eb}.card{background:#212228!important;border-color:#33353c!important}.mark{background:#2a2b31!important}}
.wrap{max-width:640px;margin:0 auto}
h1{font-size:22px;margin:0 0 4px}
.sub{color:#65676b;margin:0 0 20px}
.card{background:#fff;border:1px solid #e3e6ea;border-radius:12px;padding:20px;margin:0 0 16px}
ol{margin:0;padding-left:20px}
li{margin:0 0 10px}
.mark{display:inline-block;background:#eef1f6;border:1px dashed #9aa2ad;border-radius:10px;padding:10px 16px;margin:6px 0;text-decoration:none;color:#1b74e4;font-weight:600;cursor:grab}
a.btn{display:inline-block;background:#1b74e4;color:#fff;text-decoration:none;padding:8px 14px;border-radius:8px;font-weight:600}
textarea{width:100%;box-sizing:border-box;min-height:70px;font-family:ui-monospace,Consolas,monospace;font-size:13px;border:1px solid #c9cdd4;border-radius:8px;padding:8px}
button{background:#1b74e4;color:#fff;border:0;border-radius:8px;padding:8px 14px;font-weight:600;cursor:pointer;font-size:15px}
.ok{color:#1a7f37;font-weight:600}.err{color:#c01c28;font-weight:600}
code{background:rgba(127,127,127,.18);padding:1px 5px;border-radius:4px}
.muted{color:#65676b;font-size:14px}
</style></head>
<body><div class="wrap">
<h1>Connect your Meta account</h1>
<p class="sub">This page hands your Meta access token to the Offline Meta Editor running on this computer. It only talks to <code>127.0.0.1</code> on your own machine.</p>

<div class="card">
<b>The quick way &mdash; one click from now on</b>
<ol>
<li><b>Drag this button to your bookmarks bar:</b><br>
<a class="mark" href="__MARK__" onclick="return false" draggable="true">&#9889; Send token to editor</a>
<div class="muted">A bookmark can't run from here &mdash; drag it up to the bar first.</div></li>
<li>Open the <a class="btn" href="__EXPLORER__" target="_blank" rel="noopener">Graph API Explorer</a>, pick your app, add the <code>ads_read</code> and <code>ads_management</code> permissions and click <b>Generate Access Token</b>. <span class="muted">To make it last ~60 days, paste it in the <a href="__DEBUGGER__" target="_blank" rel="noopener">Access Token Debugger</a> and click <b>Extend</b>.</span></li>
<li>On that page, click your new <b>&#9889; Send token to editor</b> bookmark. The editor picks it up automatically.</li>
</ol>
</div>

<div class="card">
<b>Or paste it here</b>
<p class="muted" style="margin:4px 0 10px">If the bookmark can't read the field, copy the token and paste it below.</p>
<textarea id="t" placeholder="EAA..." spellcheck="false"></textarea>
<div style="margin-top:10px"><button onclick="send()">Send to editor</button> <span id="s"></span></div>
</div>

<p class="muted">You can close this tab once the editor says it's connected.</p>
</div>
<script>
function send(){
  var t=document.getElementById('t').value.trim(), s=document.getElementById('s');
  if(t.length<20){s.className='err';s.textContent='That does not look like a token.';return;}
  s.className='muted';s.textContent='Sending...';
  fetch('http://127.0.0.1:__PORT__/token?s=__SECRET__',{method:'POST',headers:{'Content-Type':'text/plain'},body:t})
   .then(function(r){if(!r.ok)throw new Error('status '+r.status);return r.text();})
   .then(function(){s.className='ok';s.textContent='✓ Sent. Back to the editor.';})
   .catch(function(){s.className='err';s.textContent='Could not reach the editor. Is its Connect screen still open?';});
}
</script>
</body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_check() {
        assert!(looks_like_token("EAABwzLixnjYBO1234567890abcdef"));
        assert!(!looks_like_token("short"));
        assert!(!looks_like_token("has space in it here padding padding"));
    }

    #[test]
    fn secret_from_query() {
        assert_eq!(query_secret("/token?s=abc123").as_deref(), Some("abc123"));
        assert_eq!(query_secret("/token?x=1&s=abc").as_deref(), Some("abc"));
        assert_eq!(query_secret("/token"), None);
    }

    #[test]
    fn secrets_differ() {
        assert_ne!(random_secret(), random_secret());
        assert_eq!(random_secret().len(), 32);
    }

    #[test]
    fn bookmarklet_and_page_carry_port_and_secret() {
        let html = landing_html(54321, "deadbeef");
        assert!(html.contains("54321"));
        assert!(html.contains("deadbeef"));
        assert!(html.contains("javascript:"));
        assert!(html.contains("Graph API Explorer"));
        // The bookmarklet href is HTML-escaped (quotes become &quot;).
        assert!(html.contains("&#9889; Send token to editor"));
        let mark = bookmarklet(54321, "deadbeef");
        assert!(mark.starts_with("javascript:"));
        assert!(mark.contains("127.0.0.1"));
    }
}
