//! All server requests use an ephemeral IPv4 loopback port. Signing keys
//! exist only in the test process and the openssl child's pipes.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::{
    rand::SystemRandom,
    signature::{RsaKeyPair, RSA_PKCS1_SHA256},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    io::{BufRead, BufReader},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{Arc, Mutex, OnceLock},
    thread,
};

#[derive(Default)]
struct Memory(RefCell<HashMap<String, Vec<u8>>>);
impl Store for Memory {
    fn load(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        Ok(self.0.borrow().get(id).cloned().map(Zeroizing::new))
    }
    fn save(&self, id: &str, data: &[u8]) -> Result<()> {
        // Nobody could sign out of an account that the list does not have.
        let listed = |list: &Vec<u8>| String::from_utf8_lossy(list).contains(id);
        assert!(id == INDEX || self.0.borrow().get(INDEX).is_some_and(listed));
        self.0.borrow_mut().insert(id.into(), data.into());
        Ok(())
    }
    fn clear(&self, id: &str) -> Result<()> {
        self.0.borrow_mut().remove(id);
        Ok(())
    }
}

fn keys() -> &'static (RsaKeyPair, Value) {
    static KEYS: OnceLock<(RsaKeyPair, Value)> = OnceLock::new();
    KEYS.get_or_init(|| {
        let der = Command::new("openssl")
            .args(["genpkey", "-algorithm", "RSA", "-outform", "DER"])
            .stderr(Stdio::null())
            .output()
            .unwrap()
            .stdout;
        let mut rsa = Command::new("openssl")
            .args(["rsa", "-inform", "DER", "-modulus", "-noout"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        rsa.stdin.take().unwrap().write_all(&der).unwrap();
        let modulus = String::from_utf8(rsa.wait_with_output().unwrap().stdout).unwrap();
        let n = B64.encode(hex::decode(modulus.trim().strip_prefix("Modulus=").unwrap()).unwrap());
        (
            RsaKeyPair::from_der(&der)
                .or_else(|_| RsaKeyPair::from_pkcs8(&der))
                .unwrap(),
            json!({"keys":[{"kid":"test","kty":"RSA","alg":"RS256","n":n,"e":"AQAB"}]}),
        )
    })
}

fn signed(nonce: &str, case: &str) -> String {
    let (key, _) = keys();
    let mut claims = json!({"nonce":nonce,"aud":"oaiapp_test","iss":ISSUER,"sub":"alice","exp":now()+3600,"email":"a@example.org"});
    match case {
        "nonce" | "aud" | "iss" | "sub" => claims[case] = json!("wrong"),
        "exp" => claims["exp"] = json!(now() - 120),
        "iat" | "nbf" => claims[case] = json!(now() + 120),
        "nbf text" => claims["nbf"] = json!((now() + 120).to_string()),
        "skew" => {
            claims["iat"] = json!(now() + 30);
            claims["nbf"] = json!(now() + 30);
            claims["exp"] = json!(now() - 20);
            claims["name"] = json!({"unexpected":"shape"});
        }
        _ => {}
    }
    let payload = format!(
        "{}.{}",
        B64.encode(br#"{"alg":"RS256","kid":"test"}"#),
        B64.encode(claims.to_string())
    );
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        payload.as_bytes(),
        &mut sig,
    )
    .unwrap();
    if case == "signature" {
        sig[0] ^= 1;
    }
    format!("{payload}.{}", B64.encode(sig))
}

fn fields(query: &str) -> HashMap<String, String> {
    form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

fn serve(
    handler: impl FnMut(String, String) -> (u16, String) + Send + 'static,
) -> (Http, thread::JoinHandle<()>) {
    serve_many(1, handler)
}

fn serve_many(
    count: usize,
    mut handler: impl FnMut(String, String) -> (u16, String) + Send + 'static,
) -> (Http, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut http = Http::new();
    http.server = Some(format!("http://{}", listener.local_addr().unwrap()));
    let worker = thread::spawn(move || {
        for _ in 0..count {
            let (mut client, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
            }
            let len = headers
                .to_lowercase()
                .lines()
                .find_map(|s| {
                    s.strip_prefix("content-length: ")
                        .map(|v| v.parse().unwrap())
                })
                .unwrap_or(0);
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let stream = headers.starts_with("POST /responses ");
            let (status, body) = handler(headers, String::from_utf8(body).unwrap());
            respond(&mut client, status, &body, stream);
        }
    });
    (http, worker)
}

fn respond(client: &mut TcpStream, status: u16, body: &str, stream: bool) {
    let mime = if stream {
        "text/event-stream"
    } else {
        "application/json"
    };
    let _=write!(client,"HTTP/1.1 {status} Test\r\nx-request-id: req_1234abcd\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
}

fn token() -> Value {
    json!({"access_token":"sample","refresh_token":"replacement","token_type":"Bearer","expires_in":3600,
        "scope":"openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"})
}

fn login(store: &Memory, registry: &mut Registry, case: &'static str) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut http = Http::new();
    http.server = Some(format!("http://{}", listener.local_addr().unwrap()));
    let pending = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    let q = pending.clone();
    let early = matches!(case, "state" | "denied" | "cancel" | "client");
    let worker = thread::spawn(move || {
        if early {
            return;
        }
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        assert!(headers.starts_with("POST /api/accounts/oauth/token "));
        let len = headers
            .to_lowercase()
            .lines()
            .find_map(|s| {
                s.strip_prefix("content-length: ")
                    .map(|v| v.parse().unwrap())
            })
            .unwrap();
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        let form = fields(&String::from_utf8(body).unwrap());
        let params = q.lock().unwrap();
        assert_eq!(form["client_id"], "oaiapp_test");
        assert_eq!(form["redirect_uri"], params["redirect_uri"]);
        assert_eq!(form["resource"], RESOURCE);
        use sha2::Digest;
        assert_eq!(
            B64.encode(sha2::Sha256::digest(form["code_verifier"].as_bytes())),
            params["code_challenge"]
        );
        let mut response = token();
        response["id_token"] = signed(&params["nonce"], case).into();
        response["earliest_refresh_at"] = json!("2026-12-16T00:00:00Z");
        if case == "scope" {
            response["scope"] = json!("openid profile email");
        }
        respond(&mut socket, 200, &response.to_string(), false);
        let (mut socket, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&socket).read_line(&mut line).unwrap();
        assert!(line.starts_with("GET /.well-known/jwks.json "));
        respond(&mut socket, 200, &keys().1.to_string(), false);
    });
    let old = registry.accounts.first().map(|a| a.id.clone());
    let result = registry.login(store, &http, old.as_deref(), |uri| {
        let p = fields(
            uri.strip_prefix("https://auth.openai.com/api/accounts/authorize?")
                .unwrap(),
        );
        if old.is_none() {
            assert_eq!(p["client_id"], "dynamic_agent_client");
            assert_eq!(p["agent_name_hint"], "Workspace");
        } else {
            assert_eq!(p["client_id"], "oaiapp_test");
            assert!(!p.contains_key("agent_name_hint"));
        }
        assert_eq!(p["resource"], RESOURCE);
        assert_eq!(p["code_challenge_method"], "S256");
        let addr = p["redirect_uri"]
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/auth/callback")
            .unwrap();
        assert!(addr.starts_with("127.0.0.1:"));
        if case == "cancel" {
            return Err(Timeout);
        }
        let state = &p["state"];
        if case == "state" || case == "skew" {
            drop(TcpStream::connect(addr).unwrap());
            for (path, host, query) in [
                ("/favicon.ico", addr, state.as_str()),
                ("/auth/callback", "localhost", state.as_str()),
                ("/auth/callback", addr, "wrong"),
            ] {
                let mut stray = TcpStream::connect(addr).unwrap();
                write!(
                    stray,
                    "GET {path}?state={query}&error=access_denied HTTP/1.1\r\nHost: {host}\r\n\r\n"
                )
                .unwrap();
            }
        }
        let fields = match case {
            "denied" => "error=access_denied",
            "client" | "state" => "code=x",
            _ => "code=x&client_id=oaiapp_test",
        };
        *pending.lock().unwrap() = p.clone();
        let mut browser = TcpStream::connect(addr).unwrap();
        write!(
            browser,
            "GET /auth/callback?state={state}&{fields} HTTP/1.1\r\nHost: {addr}\r\n\r\n"
        )
        .unwrap();
        Ok(())
    });
    worker.join().unwrap();
    result
}

#[test]
fn login_and_reauthorization() {
    let store = Memory::default();
    let mut r = Registry::default();
    let id = login(&store, &mut r, "skew").unwrap();
    let host = r.host.clone();
    assert_eq!(r.load_grant(&store, &id).unwrap().subject, "alice");
    assert_eq!(login(&store, &mut r, "sub"), Err(Authentication));
    assert_eq!(login(&store, &mut r, "ok").unwrap(), id);
    assert_eq!(r.host, host);
    assert_eq!(r.accounts.len(), 1);
    assert!(!r.status().to_string().contains("replacement"));
}

#[test]
fn invalid_authorizations() {
    for case in [
        "state",
        "client",
        "nonce",
        "signature",
        "iss",
        "aud",
        "exp",
        "iat",
        "nbf",
        "nbf text",
        "denied",
        "scope",
        "cancel",
    ] {
        let store = Memory::default();
        let mut r = Registry::default();
        assert_eq!(
            login(&store, &mut r, case),
            Err(match case {
                "denied" | "scope" => PermissionDenied,
                "cancel" => Timeout,
                _ => Authentication,
            }),
            "{case}"
        );
        assert!(r.accounts.iter().all(|a| !a.signed_in));
        if case == "scope" {
            assert!(r.accounts[0].disabled);
        }
    }
}

#[test]
fn models_refresh_and_expiry() {
    let store = Memory::default();
    let mut r = Registry::default();
    let id = login(&store, &mut r, "ok").unwrap();
    let (http, server) = serve(|h, _| {
        assert!(h.starts_with("GET /models "));
        assert!(h.to_lowercase().contains("authorization: bearer sample"));
        (200,json!({"models":[{"visibility":"hide"},{"visibility":"list","slug":10},{"visibility":"list","slug":"bad","display_name":null},{"visibility":"list","slug":"gpt-6-luna","display_name":"Luna"}]}).to_string())
    });
    assert_eq!(
        r.catalog(&store, &http, &id).unwrap()["models"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    server.join().unwrap();
    let mut g = r.load_grant(&store, &id).unwrap();
    g.saved_at = 0;
    g.tokens.refresh_token = "old".into();
    save(&store, &id, &g).unwrap();
    let (http, server) = serve(|_, body| {
        let params = fields(&body);
        assert_eq!(params["refresh_token"], "old");
        assert_eq!(params["resource"], RESOURCE);
        assert!(!params.contains_key("scope"));
        let mut rotated = token();
        rotated["id_token"] = json!(null);
        rotated["scope"] = json!(null);
        rotated["earliest_refresh_at"] = json!(now() * 1000);
        (200, rotated.to_string())
    });
    r.renew(&store, &http, &id).unwrap();
    server.join().unwrap();
    let mut g = r.load_grant(&store, &id).unwrap();
    assert_eq!(g.tokens.refresh_token, "replacement");
    assert_eq!(g.tokens.earliest_refresh_at, None);
    g.saved_at = 0;
    save(&store, &id, &g).unwrap();
    let (http, server) = serve(|_, _| (400, r#"{"error":"invalid_grant"}"#.into()));
    assert!(matches!(r.renew(&store, &http, &id), Err(SignInExpired)));
    server.join().unwrap();
    assert!(store.load(&id).unwrap().is_none());
    assert_eq!(r.accounts[0].client, "oaiapp_test");
}

#[test]
fn bounded_streams() {
    let model = Model {
        slug: "gpt-6-luna".into(),
        name: "Luna".into(),
        effort: Some("none".into()),
    };
    let req = Request {
        profile: "test",
        model: &model.slug,
        instructions: "choose",
        text: "hello",
        png: None,
        functions: vec![json!({"type":"function","name":"reply"})],
    };
    let body = req.body(&model).unwrap();
    let item = json!({"type":"function_call","namespace":"workspace","status":"completed","name":"reply","arguments":"{}"});
    let ok = format!(
        "data: {}\n\n",
        json!({"type":"response.completed","response":{"status":"completed","output":[item],"usage":{"output_tokens":20}}})
    );
    let heavy = [
        json!({"type":"response.future_event"}),
        json!({"type":"response.output_item.added","item":{"type":"future"}}),
        json!({"type":"response.output_item.added","item":{"type":"message","phase":"commentary"},"output_index":1}),
        json!({"type":"response.output_text.delta","output_index":1,"delta":"Working"}),
        json!({"type":"response.output_text.annotation.added"}),
        json!({"type":"response.completed","response":{"status":"completed",
            "output":[{"type":"future"},{"type":"message","phase":"commentary"},
                {"type":"reasoning","encrypted_content":"a".repeat(90_000)},item],
            "usage":{"output_tokens":9000,"output_tokens_details":{"reasoning_tokens":8990}}}}),
    ].iter().map(|event|format!("data: {event}\n\n")).collect::<String>();
    let refusal = [
        json!({"type":"response.refusal.delta","delta":"No"}),
        json!({"type":"response.refusal.done","refusal":"No"}),
        json!({"type":"response.completed","response":{"status":"completed","output":[
            {"type":"message","status":"completed","role":"assistant","content":[{"type":"refusal","refusal":"No"}]}
        ]}}),
    ].iter().map(|event|format!("data: {event}\n\n")).collect::<String>();
    let message = json!({"type":"message","role":"assistant","content":[
        {"type":"output_text","text":"One."},{"type":"output_text","text":"Two."}]});
    // The final event names no output here. The finished items came before it.
    let streamed = |items: &[&Value]| {
        items
            .iter()
            .map(|item| json!({"type":"response.output_item.done","item":item}))
            .chain([json!({"type":"response.completed","response":{"output":[]}})])
            .map(|event| {
                format!(
                    "id: 1\nevent: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap()
                )
            })
            .collect::<String>()
    };
    let cut = streamed(&[&item]);
    let cut = cut
        .split("id: 1\nevent: response.completed")
        .next()
        .unwrap()
        .to_owned();
    let quota="data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"subscription_sharing_usage_limit_exceeded\"}}}\n\n";
    for (status, data, expected) in [
        (
            200,
            ok.clone(),
            Ok(Output::Function {
                name: "reply".into(),
                arguments: "{}".into(),
            }),
        ),
        (
            200,
            streamed(&[&item]),
            Ok(Output::Function {
                name: "reply".into(),
                arguments: "{}".into(),
            }),
        ),
        (
            200,
            streamed(&[&message, &item]),
            Ok(Output::Function {
                name: "reply".into(),
                arguments: "{}".into(),
            }),
        ),
        (
            200,
            streamed(&[&message]),
            Ok(Output::Text("One.\nTwo.".into())),
        ),
        (200, streamed(&[&item, &item]), Err(MalformedOutput)),
        (200, streamed(&[]), Err(MalformedOutput)),
        (200, cut, Err(MalformedOutput)),
        (200, quota.to_owned(), Err(Quota)),
        (429, "{}".into(), Err(ChatgptUnavailable)),
        (
            401,
            r#"{"detail":"unauthorized"}"#.into(),
            Err(Authentication),
        ),
        (403, "{}".into(), Err(PlanUnavailable)),
        (302, "".into(), Err(ChatgptUnavailable)),
        (200, "data: {}\n\n".into(), Err(MalformedOutput)),
        (
            200,
            format!("{ok}{quota}"),
            Ok(Output::Function {
                name: "reply".into(),
                arguments: "{}".into(),
            }),
        ),
        (
            200,
            heavy,
            Ok(Output::Function {
                name: "reply".into(),
                arguments: "{}".into(),
            }),
        ),
        (
            200,
            refusal,
            Ok(Output::Text(
                "ChatGPT declined this request. Try asking another way.".into(),
            )),
        ),
        (200, ":".repeat(262145), Err(MalformedOutput)),
        (
            200,
            format!(":{}\n\n", "a".repeat(65536)).repeat(17),
            Err(MalformedOutput),
        ),
        (
            200,
            "data: {\"type\":\"response.created\"}\n\n".into(),
            Err(MalformedOutput),
        ),
        (200, ok.replace("workspace", "other"), Err(MalformedOutput)),
        (
            200,
            format!(
                "data: {}\n\n",
                json!({"type":"response.completed","response":{"status":"completed","output":[item,item]}})
            ),
            Err(MalformedOutput),
        ),
    ] {
        let (http, server) = serve(move |h, b| {
            assert!(h.starts_with("POST /responses "));
            let v: Value = serde_json::from_str(&b).unwrap();
            assert_eq!(v["store"], false);
            assert_eq!(v["stream"], true);
            assert!(v.get("temperature").is_none() && v.get("max_output_tokens").is_none());
            assert_eq!(v["reasoning"]["effort"], "none");
            assert_eq!(v["tools"][0]["type"], "namespace");
            assert_eq!(v["parallel_tool_calls"], false);
            (status, data.clone())
        });
        assert_eq!(
            http.responses("sample", &body).and_then(|b| req.parse(b)),
            expected
        );
        server.join().unwrap();
        assert!(matches!(http.responses("sample", &body), Err(Offline)));
    }
}

#[test]
#[ignore = "only on a disposable Secret Service with a private bus"]
fn keyring_roundtrip() {
    assert_eq!(
        std::env::var("WORKSPACE_TEST_KEYRING").as_deref(),
        Ok("ephemeral")
    );
    let store = keyring().unwrap();
    let other = keyring::Service::open(c"workspace.claude", c"Workspace Claude").unwrap();
    let id = hex::encode(oauth::random::<16>().unwrap());
    assert!(account(&id).unwrap().is_none());
    let guard = lock().unwrap();
    assert!(matches!(account(&id), Err(AccountBusy)));
    drop(guard);
    assert!(store.load(&id).unwrap().is_none());
    store.save(&id, b"synthetic").unwrap();
    store.save(&id, b"updated").unwrap();
    assert_eq!(store.load(&id).unwrap().unwrap().as_slice(), b"updated");
    // Another program name never finds it, even with the same number.
    assert!(other.load(&id).unwrap().is_none());
    store.clear(&id).unwrap();
    assert!(store.load(&id).unwrap().is_none());
}

#[test]
fn quota_pauses_requests_and_revocation_keeps_the_registration() {
    let store = Memory::default();
    let mut r = Registry::default();
    let id = login(&store, &mut r, "ok").unwrap();
    let (http, server) = serve_many(4, |headers, body| {
        let path = headers.split_ascii_whitespace().nth(1).unwrap();
        match path {
            "/models"=>(200,json!({"models":[{"slug":"gpt-6-luna","display_name":"Luna","visibility":"list"}]}).to_string()),
            "/responses"=>(429,json!({"error":{"code":"subscription_sharing_usage_limit_exceeded"}}).to_string()),
            "/.well-known/openid-configuration"=>(200,json!({"issuer":ISSUER,"revocation_endpoint":format!("{ISSUER}/api/accounts/oauth/revoke")}).to_string()),
            "/api/accounts/oauth/revoke"=>{
                let form=fields(&body);
                assert_eq!(form["client_id"],"oaiapp_test");
                assert_eq!(form["token_type_hint"],"refresh_token");
                assert_eq!(form["token"],"replacement");
                (200,String::new())
            }
            _=>panic!("unexpected route"),
        }
    });
    r.catalog(&store, &http, &id).unwrap();
    for _ in 0..2 {
        let req = Request {
            profile: &id,
            model: "gpt-6-luna",
            instructions: "demo",
            text: "hello",
            png: None,
            functions: vec![],
        };
        assert_eq!(r.request(&store, &http, &req), Err(Quota));
        // Even when the token expires, a paused request must stay offline.
        let mut grant = r.load_grant(&store, &id).unwrap();
        grant.saved_at = 0;
        save(&store, &id, &grant).unwrap();
    }
    assert_eq!(r.logout(&store, &http, &id).unwrap()["revoked"], true);
    server.join().unwrap();
    assert!(store.load(&id).unwrap().is_none());
    assert_eq!(
        Registry::load(&store).unwrap().account(&id).unwrap().client,
        "oaiapp_test"
    );
    assert_eq!(login(&store, &mut r, "ok").unwrap(), id);
    assert_eq!(r.logout(&store, &http, &id).unwrap()["revoked"], false);
    assert!(store.load(&id).unwrap().is_none());
}

#[test]
fn documented_failures() {
    for (status, code, expected) in [
        (
            403,
            "subscription_sharing_user_not_eligible",
            PlanUnavailable,
        ),
        (429, "subscription_sharing_usage_limit_exceeded", Quota),
        (429, "rate_limit_exceeded", ChatgptUnavailable),
        (
            503,
            "subscription_sharing_usage_unavailable",
            ChatgptUnavailable,
        ),
        (
            400,
            "subscription_sharing_unsupported_capability",
            ChatgptUnavailable,
        ),
        (
            403,
            "subscription_sharing_route_not_supported",
            ChatgptUnavailable,
        ),
        (401, "subscription_sharing_invalid_user", Authentication),
        (403, "chatpass_v2_scope_not_authorized", PermissionDenied),
        (
            403,
            "chatpass_v2_invalid_authorization_context",
            PermissionDenied,
        ),
        (
            503,
            "subscription_sharing_user_unavailable",
            ChatgptUnavailable,
        ),
        (400, "invalid_grant", SignInExpired),
        (400, "invalid_refresh_token", SignInExpired),
        (400, "token_expired", SignInExpired),
        (400, "refresh_token_expired", SignInExpired),
        (400, "refresh_token_invalidated", SignInExpired),
        (400, "refresh_token_reused", SignInExpired),
        (400, "invalid_client", ChatgptUnavailable),
    ] {
        let (http, server) = serve(move |_, _| {
            let error = if code.starts_with("subscription_") || code.starts_with("chatpass_") {
                json!({"code":code, "message":"private response body"})
            } else {
                json!(code)
            };
            (status, json!({"error":error}).to_string())
        });
        assert_eq!(http.models("sample"), Err(expected), "{code}");
        server.join().unwrap();
    }
}

#[test]
fn thinking_gaps_and_read_timeout() {
    let req = Request {
        profile: "test",
        model: "test",
        instructions: "ask",
        text: "hello",
        png: None,
        functions: vec![],
    };
    for timeout in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut http = Http::new();
        http.server = Some(format!("http://{}", listener.local_addr().unwrap()));
        if timeout {
            http.set_reply_timeout(Duration::from_secs(1));
        }
        let (done, wait) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
            }
            if !timeout {
                thread::sleep(Duration::from_secs(6));
            }
            write!(client,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {{\"type\":\"response.created\"}}\n\n").unwrap();
            if !timeout {
                thread::sleep(Duration::from_secs(11));
                let event = json!({"type":"response.completed","response":{"status":"completed","output":[
                    {"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Hello"}]}
                ]}});
                write!(client, "data: {event}\n\n").unwrap();
            }
            // The client must finish without waiting for the server to close.
            wait.recv_timeout(Duration::from_secs(4)).unwrap();
        });
        let result = http
            .responses("sample", &json!({}))
            .and_then(|b| req.parse(b));
        done.send(()).unwrap();
        server.join().unwrap();
        assert_eq!(
            result,
            if timeout {
                Err(Timeout)
            } else {
                Ok(Output::Text("Hello".into()))
            }
        );
    }
}

#[test]
fn missing_secret_is_already_signed_out() {
    let store = Memory::default();
    let mut registry = Registry::default();
    let id = login(&store, &mut registry, "ok").unwrap();
    store.clear(&id).unwrap();
    let mut http = Http::new();
    http.server = Some("http://127.0.0.1:1".into());
    let result = registry.logout(&store, &http, &id).unwrap();
    assert_eq!(result["revoked"], false);
    assert!(
        !Registry::load(&store)
            .unwrap()
            .account(&id)
            .unwrap()
            .signed_in
    );
}

/// The helper can end after it saved the grant and before the list has it.
#[test]
fn an_interrupted_sign_in_can_be_removed() {
    let store = Memory::default();
    let mut registry = Registry::default();
    let id = login(&store, &mut registry, "ok").unwrap();
    let grant = store.load(&id).unwrap().unwrap();
    let interrupted = |bytes: &[u8]| {
        let mut registry = Registry::load(&store).unwrap();
        registry.accounts[0].signed_in = false;
        save(&store, INDEX, &registry).unwrap();
        store.save(&id, bytes).unwrap();
        assert!(matches!(
            registry.load_grant(&store, &id),
            Err(Authentication)
        ));
        registry
    };

    // Signing out tells the server and removes the grant.
    let mut registry = interrupted(&grant);
    let (http, server) = serve_many(2, |headers, body| {
        if headers.starts_with("GET /.well-known/openid-configuration ") {
            let endpoint = format!("{ISSUER}/api/accounts/oauth/revoke");
            let found = json!({"issuer":ISSUER,"revocation_endpoint":endpoint});
            return (200, found.to_string());
        }
        assert!(headers.starts_with("POST /api/accounts/oauth/revoke "));
        assert_eq!(fields(&body)["token"], token()["refresh_token"]);
        (200, String::new())
    });
    let result = registry.logout(&store, &http, &id).unwrap();
    server.join().unwrap();
    assert_eq!(result["revoked"], true);
    assert!(store.load(&id).unwrap().is_none());

    // So does one that nobody can read, or that a new sign-in turns down.
    let mut http = Http::new();
    http.server = Some("http://127.0.0.1:1".into());
    let mut registry = interrupted(b"{}");
    let result = registry.logout(&store, &http, &id).unwrap();
    assert_eq!(result["revoked"], false);
    assert!(store.load(&id).unwrap().is_none());
    let mut registry = interrupted(b"{}");
    registry.accounts[0].signed_in = true;
    registry.logout(&store, &http, &id).unwrap();
    assert!(store.load(&id).unwrap().is_none());
    assert!(!registry.account(&id).unwrap().signed_in);
    let mut registry = interrupted(&grant);
    assert_eq!(login(&store, &mut registry, "scope"), Err(PermissionDenied));
    assert!(store.load(&id).unwrap().is_none());
}

// Exercise Linux parent-death handling across three real processes. The
// loopback server delays the replacement until the request worker is dead.
#[test]
fn cancel_during_renewal() {
    fn child(role: &str, port: u16) -> std::process::Child {
        Command::new("/proc/self/exe")
            .args(["--exact", "tests::cancel_during_renewal"])
            .env("WORKSPACE_TEST_RENEWAL_ROLE", role)
            .env("WORKSPACE_TEST_RENEWAL_PORT", port.to_string())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }
    if let Ok(role) = std::env::var("WORKSPACE_TEST_RENEWAL_ROLE") {
        let port: u16 = std::env::var("WORKSPACE_TEST_RENEWAL_PORT")
            .unwrap()
            .parse()
            .unwrap();
        if role == "request" {
            assert!(prepare_worker(&[role]));
            child("renew", port).wait().unwrap();
            panic!("request worker should have been cancelled");
        }
        assert_eq!(role, "renew");
        assert!(prepare_worker(&[role, "profile".into()]));
        let store = Memory::default();
        let mut registry = Registry::default();
        let id = login(&store, &mut registry, "ok").unwrap();
        let mut g = registry.load_grant(&store, &id).unwrap();
        g.saved_at = 0;
        g.tokens.refresh_token = "old".into();
        save(&store, &id, &g).unwrap();
        let mut http = Http::new();
        http.server = Some(format!("http://127.0.0.1:{port}"));
        registry.renew(&store, &http, &id).unwrap();
        let saved = registry.load_grant(&store, &id).unwrap();
        assert_eq!(saved.tokens.refresh_token, "replacement");
        TcpStream::connect(("127.0.0.1", port))
            .unwrap()
            .write_all(b"saved\n")
            .unwrap();
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let accept = || {
        let limit = std::time::Instant::now() + Duration::from_secs(8);
        while std::time::Instant::now() < limit {
            if let Ok((socket, _)) = listener.accept() {
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                return socket;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("no response from renewal");
    };
    let mut worker = child("request", listener.local_addr().unwrap().port());
    let mut socket = accept();
    let mut reader = BufReader::new(&socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
    }
    assert!(headers.starts_with("POST /api/accounts/oauth/token "));
    worker.kill().unwrap();
    worker.wait().unwrap();
    respond(&mut socket, 200, &token().to_string(), false);
    drop(socket);
    let mut ack = String::new();
    BufReader::new(accept()).read_line(&mut ack).unwrap();
    assert_eq!(ack, "saved\n");
}

/// A real plan answered with status 200 but no stream header, so every
/// spoken request failed. The content decides now, not its header.
#[test]
fn replies_do_not_need_the_stream_header() {
    let model = Model {
        slug: "gpt-6-luna".into(),
        name: "Luna".into(),
        effort: None,
    };
    let req = Request {
        profile: "test",
        model: &model.slug,
        instructions: "choose",
        text: "hello",
        png: None,
        functions: vec![json!({"type":"function","name":"reply"})],
    };
    let body = req.body(&model).unwrap();
    let done = json!({"status":"completed","output":[
        {"type":"function_call","namespace":"workspace","name":"reply","arguments":"{}"}]});
    let stream = format!(
        "data: {}\n\n",
        json!({"type":"response.completed","response":done})
    );
    let call = || {
        Ok(Output::Function {
            name: "reply".into(),
            arguments: "{}".into(),
        })
    };
    let quota = json!({"error":{"code":"subscription_sharing_usage_limit_exceeded"}});
    let mut half = done.clone();
    half["status"] = json!("in_progress");
    let mut unsaid = done.clone();
    unsaid.as_object_mut().unwrap().remove("status");
    for (header, data, expected) in [
        ("", stream.clone(), call()),
        ("Content-Type: text/plain\r\n", stream.clone(), call()),
        (
            "Content-Type: text/event-stream; charset=utf-8\r\n",
            stream,
            call(),
        ),
        (
            "Content-Type: application/json\r\n",
            done.to_string(),
            call(),
        ),
        ("", format!("\r\n{done}"), call()),
        ("", quota.to_string(), Err(Quota)),
        ("", half.to_string(), Err(MalformedOutput)),
        ("", unsaid.to_string(), Err(MalformedOutput)),
        ("", "{}".into(), Err(MalformedOutput)),
        ("", "{\"status\":".into(), Err(MalformedOutput)),
        (
            "",
            format!("{{{}", " ".repeat(1 << 20)),
            Err(MalformedOutput),
        ),
        (
            "Content-Type: text/html\r\n",
            "<html>data: {}</html>".into(),
            Err(MalformedOutput),
        ),
        ("", String::new(), Err(MalformedOutput)),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut http = Http::new();
        http.server = Some(format!("http://{}", listener.local_addr().unwrap()));
        let server = thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut head).unwrap(), 0);
            }
            let len = head
                .to_lowercase()
                .lines()
                .find_map(|s| {
                    s.strip_prefix("content-length: ")
                        .map(|v| v.parse().unwrap())
                })
                .unwrap_or(0);
            reader.read_exact(&mut vec![0; len]).unwrap();
            let _ = write!(
                client,
                "HTTP/1.1 200 OK\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            );
        });
        assert_eq!(
            http.responses("sample", &body).and_then(|b| req.parse(b)),
            expected,
            "{header:?}"
        );
        server.join().unwrap();
    }
}
