use super::{http::Http, Account, Result, Tokens, ISSUER, RESOURCE, TOKEN_PATH};
use crate::Error::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const DYNAMIC: &str = "dynamic_agent_client";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes).map_err(|_| Internal)?;
    Ok(bytes)
}

pub(super) fn host_id() -> Result<String> {
    let mut id = random::<16>()?;
    id[6] = (id[6] & 15) | 0x40;
    id[8] = (id[8] & 63) | 0x80;
    let s = hex::encode(id);
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    ))
}

#[derive(Deserialize)]
pub(super) struct Identity {
    pub sub: String,
    #[serde(default, deserialize_with = "super::optional_string")]
    pub email: String,
    #[serde(default, deserialize_with = "super::optional_string")]
    pub name: String,
    iat: Option<u64>,
    // Checked here: jsonwebtoken before 10.3 skips a "not before" that is not a number.
    nbf: Option<u64>,
    nonce: String,
    azp: Option<String>,
    aud: Value,
}

fn verify(http: &Http, token: &str, client: &str, nonce: &str) -> Result<Identity> {
    let header = decode_header(token).map_err(|_| Authentication)?;
    let kid = header.kid.filter(|s| !s.is_empty()).ok_or(Authentication)?;
    if header.alg != Algorithm::RS256 {
        return Err(Authentication);
    }
    let jwks: Value = http.auth("/.well-known/jwks.json")?;
    let mut keys = jwks["keys"]
        .as_array()
        .ok_or(Authentication)?
        .iter()
        .filter(|k| k["kid"] == kid);
    let key = keys.next().ok_or(Authentication)?;
    if keys.next().is_some()
        || key["kty"] != "RSA"
        || (!key["use"].is_null() && key["use"] != "sig")
        || (!key["alg"].is_null() && key["alg"] != "RS256")
    {
        return Err(Authentication);
    }
    let key = DecodingKey::from_rsa_components(
        key["n"].as_str().ok_or(Authentication)?,
        key["e"].as_str().ok_or(Authentication)?,
    )
    .map_err(|_| Authentication)?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.leeway = 60;
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[client]);
    validation.set_required_spec_claims(&["iss", "sub", "exp", "aud"]);
    let id = decode::<Identity>(token, &key, &validation)
        .map_err(|_| Authentication)?
        .claims;
    let latest = super::now() + validation.leeway;
    if id.iat.is_some_and(|t| t > latest)
        || id.nbf.is_some_and(|t| t > latest)
        || id.nonce != nonce
        || id.sub.is_empty()
        || id.azp.as_deref().is_some_and(|s| s != client)
        || (id.aud.as_array().is_some_and(|a| a.len() > 1) && id.azp.is_none())
    {
        return Err(Authentication);
    }
    Ok(id)
}

struct Attempt {
    state: String,
    nonce: String,
    verifier: Zeroizing<String>,
    redirect: String,
}

impl Attempt {
    fn url(&self, host: &str, client: Option<&str>, reconsent: bool) -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        if let Some(id) = client {
            query.append_pair("client_id", id);
            if reconsent {
                query.append_pair("prompt", "consent");
            }
        } else {
            query
                .append_pair("client_id", DYNAMIC)
                .append_pair("agent_name_hint", "Workspace");
        }
        query
            .append_pair("ext_agent_host_id", host)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &self.redirect)
            .append_pair("scope", SCOPES)
            .append_pair("resource", RESOURCE)
            .append_pair("state", &self.state)
            .append_pair("nonce", &self.nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair(
                "code_challenge",
                &B64.encode(Sha256::digest(self.verifier.as_bytes())),
            );
        format!("{ISSUER}/api/accounts/authorize?{}", query.finish())
    }

    fn callback(&self, query: &str, existing: Option<&str>) -> Result<(String, Zeroizing<String>)> {
        let mut fields = HashMap::new();
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            if fields.insert(k, v).is_some() {
                return Err(Authentication);
            }
        }
        if fields.get("state").map(|v| v.as_ref()) != Some(&self.state) {
            return Err(Authentication);
        }
        if fields.contains_key("error") {
            return Err(PermissionDenied);
        }
        let client = fields
            .get("client_id")
            .map(|v| v.as_ref())
            .or(existing)
            .ok_or(Authentication)?;
        if client == DYNAMIC
            || client.is_empty()
            || client.len() > 256
            || !client
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || existing.is_some_and(|id| id != client)
        {
            return Err(Authentication);
        }
        let code = fields
            .get("code")
            .filter(|c| !c.is_empty())
            .ok_or(Authentication)?;
        Ok((client.to_owned(), Zeroizing::new(code.to_string())))
    }
}

pub(super) fn login(
    http: &Http,
    host: &str,
    existing: Option<&Account>,
    mut open: impl FnMut(&str) -> Result<()>,
) -> Result<(String, Identity, Tokens)> {
    let mut issued = existing.map(|a| a.client.clone());
    let mut retry = true;
    loop {
        let (attempt, client, code) = authorize(
            host,
            issued.as_deref(),
            existing.is_some_and(|a| a.disabled),
            &mut open,
        )?;
        let exchanged = http.form(
            TOKEN_PATH,
            &[
                ("grant_type", "authorization_code"),
                ("client_id", &client),
                ("code", &code),
                ("code_verifier", &attempt.verifier),
                ("redirect_uri", &attempt.redirect),
                ("resource", RESOURCE),
            ],
        );
        if retry && matches!(exchanged, Err(SignInExpired)) {
            retry = false;
            issued = Some(client);
            continue;
        }
        let tokens = Tokens::parse(&exchanged?)?;
        let id = verify(http, &tokens.id_token, &client, &attempt.nonce)?;
        if existing.is_some_and(|a| a.subject != id.sub) {
            return Err(Authentication);
        }
        return Ok((client, id, tokens));
    }
}

fn authorize(
    host: &str,
    existing: Option<&str>,
    reconsent: bool,
    open: &mut impl FnMut(&str) -> Result<()>,
) -> Result<(Attempt, String, Zeroizing<String>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| Internal)?;
    let addr = listener.local_addr().map_err(|_| Internal)?;
    let attempt = Attempt {
        state: B64.encode(random::<32>()?),
        nonce: B64.encode(random::<32>()?),
        verifier: Zeroizing::new(B64.encode(random::<32>()?)),
        redirect: format!("http://{addr}{CALLBACK}"),
    };
    open(&attempt.url(host, existing, reconsent))?;
    listener.set_nonblocking(true).map_err(|_| Internal)?;
    let deadline = Instant::now() + Duration::from_secs(600);
    let host = addr.to_string();
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let Some(query) = read_callback(&mut stream, &host, deadline) else {
                    continue;
                };
                let mut states =
                    form_urlencoded::parse(query.as_bytes()).filter(|(k, _)| k == "state");
                if states.next().is_none_or(|(_, v)| v != attempt.state) || states.next().is_some()
                {
                    continue;
                }
                drop(listener);
                let callback = attempt.callback(&query, existing);
                stream
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .map_err(|_| Internal)?;
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\nReturn to Workspace Settings to check your sign-in.");
                let (client, code) = callback?;
                return Ok((attempt, client, code));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(_) => return Err(Internal),
        }
    }
    Err(Timeout)
}

// Browsers can open a speculative connection before sending the redirect.
// Bound each connection separately so a stray client cannot hold the listener.
fn read_callback(
    stream: &mut TcpStream,
    host: &str,
    deadline: Instant,
) -> Option<Zeroizing<String>> {
    let end = deadline.min(Instant::now() + Duration::from_secs(2));
    let mut bytes = Zeroizing::new([0u8; 16 * 1024]);
    let mut used: usize = 0;
    loop {
        stream
            .set_read_timeout(Some(end.checked_duration_since(Instant::now())?))
            .ok()?;
        let n = stream.read(&mut bytes[used..]).ok()?;
        if n == 0 {
            return None;
        }
        let start = used.saturating_sub(3);
        used += n;
        if bytes[start..used].windows(4).any(|s| s == b"\r\n\r\n") {
            break;
        }
    }
    let mut lines = std::str::from_utf8(&bytes[..used]).ok()?.split("\r\n");
    let target = lines
        .next()?
        .strip_prefix("GET ")?
        .strip_suffix(" HTTP/1.1")?;
    let (path, query) = target.split_once('?')?;
    if path != CALLBACK {
        return None;
    }
    let mut seen = false;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (key, value) = line.split_once(':')?;
        if key.eq_ignore_ascii_case("host") {
            if seen || value.trim() != host {
                return None;
            }
            seen = true;
        }
    }
    seen.then(|| Zeroizing::new(query.to_owned()))
}
