//! Sign in with ChatGPT for Workspace. Run account operations in a disposable
//! process. Only account labels, model choices and the final reply cross IPC.
mod http;
pub mod keyring;
mod oauth;
mod responses;

use http::Http;
pub use responses::{Model, Output, Request};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    process::Stdio,
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};
use Error::*;

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const TOKEN_PATH: &str = "/api/accounts/oauth/token";
const INDEX: &str = "registrations";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Error {
    InvalidConfig,
    Authentication,
    SignInExpired,
    PlanUnavailable,
    PermissionDenied,
    Offline,
    Keyring,
    AccountBusy,
    NeedsRenewal,
    ChatgptUnavailable,
    Quota,
    MalformedOutput,
    Timeout,
    Internal,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Where secrets are. Tests keep them in memory.
pub trait Store {
    fn load(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>>;
    fn save(&self, id: &str, data: &[u8]) -> Result<()>;
    fn clear(&self, id: &str) -> Result<()>;
}

fn keyring() -> Result<keyring::Service> {
    keyring::Service::open(c"workspace.chatgpt", c"Workspace ChatGPT")
}

fn save(store: &impl Store, id: &str, data: &impl Serialize) -> Result<()> {
    store.save(
        id,
        &Zeroizing::new(serde_json::to_vec(data).map_err(|_| Internal)?),
    )
}

/// Remove what the keyring has for an account. A sign-in that was cut off can
/// leave a grant that the list calls signed out.
fn forget(store: &impl Store, account: &Account) -> Result<()> {
    if account.signed_in || store.load(&account.id)?.is_some() {
        store.clear(&account.id)?;
    }
    Ok(())
}

fn now() -> u64 {
    jsonwebtoken::get_current_timestamp()
}

fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(|c| c.is_control() ||
        matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

// Optional metadata can change shape. Identity, access, expiry and the
// granted permissions are still checked before accepting a new sign-in.
fn optional_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        _ => String::new(),
    })
}

fn refresh_time<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<u64>, D::Error> {
    // The access token lasts one hour. Ignore formatted dates, milliseconds
    // and values too far in the future to use for this token.
    Ok(Value::deserialize(d)?
        .as_u64()
        .filter(|t| (1_500_000_000..=now() + 3660).contains(t)))
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    #[serde(default, deserialize_with = "optional_string")]
    refresh_token: String,
    #[serde(default, deserialize_with = "optional_string")]
    id_token: String,
    token_type: String,
    #[serde(default, deserialize_with = "optional_string")]
    scope: String,
    expires_in: u64,
    #[serde(default, deserialize_with = "refresh_time")]
    earliest_refresh_at: Option<u64>,
}

impl Drop for Tokens {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
        self.id_token.zeroize();
    }
}

impl Tokens {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let t: Self = serde_json::from_slice(bytes).map_err(|_| MalformedOutput)?;
        if !t.token_type.eq_ignore_ascii_case("bearer")
            || t.expires_in == 0
            || t.access_token.is_empty()
            || !t.access_token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Authentication);
        }
        Ok(t)
    }
    fn enabled(&self) -> bool {
        !self.refresh_token.is_empty()
            && [
                "resource.invoke",
                "offline_access",
                "chatgpt.tokens.use.direct",
            ]
            .iter()
            .all(|&s| self.scope.split_ascii_whitespace().any(|v| v == s))
    }
}

#[derive(Serialize, Deserialize)]
struct Grant {
    issuer: String,
    resource: String,
    client: String,
    subject: String,
    host: String,
    tokens: Tokens,
    saved_at: u64,
    models: Vec<Model>,
    #[serde(default)]
    paused: bool,
}

/// The last catalog for a signed-in profile. Reading it never renews a grant.
#[derive(Serialize)]
struct Catalog {
    models: Vec<Model>,
    paused: bool,
}

#[derive(Serialize, Deserialize)]
struct Account {
    id: String,
    label: String,
    subject: String,
    client: String,
    disabled: bool,
    signed_in: bool,
    welcomed: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Registry {
    host: String,
    accounts: Vec<Account>,
}

impl Registry {
    fn load(store: &impl Store) -> Result<Self> {
        match store.load(INDEX)? {
            Some(data) => serde_json::from_slice(&data).map_err(|_| Keyring),
            None => Ok(Self::default()),
        }
    }

    fn account(&self, id: &str) -> Result<&Account> {
        self.accounts
            .iter()
            .find(|a| a.id == id)
            .ok_or(Authentication)
    }

    fn status(&self) -> Value {
        json!({"accounts": self.accounts.iter().enumerate().map(|(i,a)| json!({
            "profile": a.id, "label":format!("{} · {}",a.label,i+1),
            "signedIn":a.signed_in, "disabled":a.disabled, "welcomed":a.welcomed,
        })).collect::<Vec<_>>()})
    }

    fn login(
        &mut self,
        store: &impl Store,
        http: &Http,
        id: Option<&str>,
        open: impl FnMut(&str) -> Result<()>,
    ) -> Result<String> {
        if self.host.is_empty() {
            self.host = oauth::host_id()?;
            save(store, INDEX, self)?;
        }
        let existing = id.map(|id| self.account(id)).transpose()?;
        let (client, identity, tokens) = oauth::login(http, &self.host, existing, open)?;
        let name = [identity.email, identity.name]
            .into_iter()
            .find(|s| label(s))
            .unwrap_or_else(|| "ChatGPT account".into());
        let index = match self.accounts.iter().position(|a| a.client == client) {
            Some(i)
                if self.accounts[i].subject == identity.sub && id == Some(&self.accounts[i].id) =>
            {
                i
            }
            Some(_) => return Err(Authentication),
            None => {
                if self.accounts.len() >= 32 {
                    return Err(InvalidConfig);
                }
                self.accounts.push(Account {
                    id: hex::encode(oauth::random::<16>()?),
                    client: client.clone(),
                    subject: identity.sub.clone(),
                    label: name.clone(),
                    signed_in: false,
                    disabled: false,
                    welcomed: false,
                });
                // First, so that no sign-in is ever stored that the list does not have.
                save(store, INDEX, self)?;
                self.accounts.len() - 1
            }
        };
        let account = &mut self.accounts[index];
        let profile = account.id.clone();
        if !tokens.enabled() {
            forget(store, account)?;
            account.disabled = true;
            account.signed_in = false;
            save(store, INDEX, self)?;
            return Err(PermissionDenied);
        }
        let grant = Grant {
            issuer: ISSUER.into(),
            resource: RESOURCE.into(),
            client,
            subject: identity.sub,
            host: self.host.clone(),
            tokens,
            saved_at: now(),
            models: vec![],
            paused: false,
        };
        save(store, &profile, &grant)?;
        account.label = name;
        account.disabled = false;
        account.signed_in = true;
        save(store, INDEX, self)?;
        Ok(profile)
    }

    fn load_grant(&self, store: &impl Store, id: &str) -> Result<Grant> {
        let a = self.account(id)?;
        if a.disabled {
            return Err(PermissionDenied);
        }
        if !a.signed_in {
            return Err(Authentication);
        }
        self.stored(store, id)
    }

    /// The grant in the keyring, also if the list does not call it signed in.
    fn stored(&self, store: &impl Store, id: &str) -> Result<Grant> {
        let a = self.account(id)?;
        let bytes = store.load(id)?.ok_or(Authentication)?;
        let g: Grant = serde_json::from_slice(&bytes).map_err(|_| Keyring)?;
        if g.issuer != ISSUER
            || g.resource != RESOURCE
            || g.host != self.host
            || g.subject != a.subject
            || g.client != a.client
            || !g.tokens.enabled()
        {
            return Err(Authentication);
        }
        Ok(g)
    }

    fn clear(&mut self, store: &impl Store, id: &str) -> Result<()> {
        let a = self
            .accounts
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or(Authentication)?;
        forget(store, a)?;
        a.signed_in = false;
        a.disabled = false;
        save(store, INDEX, self)
    }

    fn current(&self, store: &impl Store, id: &str, resume: bool) -> Result<Grant> {
        let g = self.load_grant(store, id)?;
        if g.paused && !resume {
            return Err(Quota);
        }
        if g.saved_at.saturating_add(g.tokens.expires_in) > now() + 60 {
            return Ok(g);
        }
        if g.tokens.earliest_refresh_at.is_some_and(|t| t > now()) {
            return Err(ChatgptUnavailable);
        }
        Err(NeedsRenewal)
    }

    fn renew(&mut self, store: &impl Store, http: &Http, id: &str) -> Result<()> {
        // Recheck after taking the lock. Another worker may have finished first.
        match self.current(store, id, true) {
            Ok(_) => return Ok(()),
            Err(NeedsRenewal) => {}
            Err(error) => return Err(error),
        }
        let mut g = self.load_grant(store, id)?;
        let bytes = match http.form(
            TOKEN_PATH,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &g.client),
                ("refresh_token", &g.tokens.refresh_token),
                ("resource", RESOURCE),
            ],
        ) {
            Err(SignInExpired) => {
                self.clear(store, id)?;
                return Err(SignInExpired);
            }
            other => other?,
        };
        let mut next = Tokens::parse(&bytes)?;
        if next.scope.is_empty() {
            next.scope.clone_from(&g.tokens.scope);
        }
        if !next.enabled() {
            self.clear(store, id)?;
            return Err(PermissionDenied);
        }
        // Only login uses identity claims. Do not rely on an unverified replacement ID token.
        next.id_token.zeroize();
        std::mem::swap(&mut next.id_token, &mut g.tokens.id_token);
        g.tokens = next;
        g.saved_at = now();
        save(store, id, &g)
    }

    fn catalog(&mut self, store: &impl Store, http: &Http, id: &str) -> Result<Value> {
        let mut g = self.current(store, id, true)?;
        g.models = responses::models(&http.models(&g.tokens.access_token)?)?;
        // Only a user-requested catalog refresh can resume a paused account.
        g.paused = false;
        save(store, id, &g)?;
        let mut status = self.status();
        status["models"] = json!(g.models);
        status["profile"] = json!(id);
        Ok(status)
    }

    fn request(&mut self, store: &impl Store, http: &Http, req: &Request<'_>) -> Result<Output> {
        let mut g = self.current(store, req.profile, false)?;
        let model = g
            .models
            .iter()
            .find(|m| m.slug == req.model)
            .ok_or(ChatgptUnavailable)?;
        let result = http
            .responses(&g.tokens.access_token, &req.body(model)?)
            .and_then(|body| req.parse(body));
        if matches!(result, Err(Quota)) {
            g.paused = true;
            save(store, req.profile, &g)?;
        }
        result
    }

    fn logout(&mut self, store: &impl Store, http: &Http, id: &str) -> Result<Value> {
        let mut revoked = false;
        let signed_in = self.account(id)?.signed_in;
        let g = match self.stored(store, id) {
            Ok(grant) => Some(grant),
            Err(Authentication) if store.load(id)?.is_none() => {
                // The user may have deleted the grant in a keyring manager.
                self.accounts
                    .iter_mut()
                    .find(|a| a.id == id)
                    .ok_or(Authentication)?
                    .signed_in = false;
                None
            }
            Err(e) if signed_in => return Err(e),
            // Half a sign-in that nobody can use. `clear` removes it.
            Err(_) => None,
        };
        if let Some(g) = g {
            for retry in 0..2 {
                let result = revoke(http, &g);
                if matches!(result, Err(Offline | Timeout | ChatgptUnavailable)) && retry == 0 {
                    std::thread::sleep(Duration::from_millis(300));
                } else {
                    revoked = result.is_ok();
                    break;
                }
            }
        }
        self.clear(store, id)?;
        let mut status = self.status();
        status["revoked"] = revoked.into();
        Ok(status)
    }
}

fn revoke(http: &Http, g: &Grant) -> Result<()> {
    let discovery: Value = http.auth("/.well-known/openid-configuration")?;
    let path = discovery["revocation_endpoint"]
        .as_str()
        .and_then(|s| s.strip_prefix(ISSUER))
        .filter(|s| s.starts_with('/') && !s.starts_with("//") && !s.contains(['?', '#', '\\']))
        .ok_or(Authentication)?;
    if discovery["issuer"] != ISSUER {
        return Err(Authentication);
    }
    let body = http.form(
        path,
        &[
            ("client_id", &g.client),
            ("token_type_hint", "refresh_token"),
            ("token", &g.tokens.refresh_token),
        ],
    )?;
    if !body.is_empty() {
        return Err(MalformedOutput);
    }
    Ok(())
}

fn lock() -> Result<File> {
    lock_file("workspace-chatgpt.lock")
}

/// Only one process at a time changes a saved secret.
pub fn lock_file(name: &str) -> Result<File> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or(Keyring)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(std::path::Path::new(&dir).join(name))
        .map_err(|_| Keyring)?;
    file.try_lock().map_err(|_| AccountBusy)?;
    Ok(file)
}

/// Check a saved profile in the account worker. A signed-out profile has no
/// catalog. An inaccessible keyring is a separate error.
fn account(profile: &str) -> Result<Option<Catalog>> {
    let _guard = lock()?;
    let store = keyring()?;
    let registry = Registry::load(&store)?;
    match registry.load_grant(&store, profile) {
        Ok(g) => Ok(Some(Catalog {
            models: g.models,
            paused: g.paused,
        })),
        Err(Authentication) => Ok(None),
        Err(e) => Err(e),
    }
}

// A disposable worker may be killed at any point. Only the short refresh
// process is independent. It receives a profile ID, never a request or text.
// NeedsRenewal can only occur before sending a model or catalog request.
fn with_renewal<T>(id: &str, mut operation: impl FnMut() -> Result<T>) -> Result<T> {
    match operation() {
        Err(NeedsRenewal) => {}
        other => return other,
    }
    let output = std::process::Command::new("/proc/self/exe")
        .args(["--chatgpt", "renew", id])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|_| Internal)?;
    if !output.status.success() {
        return Err(Timeout);
    }
    let reply = public_reply(&output.stdout)?;
    if reply["renewed"] != true {
        return Err(Internal);
    }
    operation()
}

fn public_reply(bytes: &[u8]) -> Result<Value> {
    let reply: Value = serde_json::from_slice(bytes).map_err(|_| Internal)?;
    if let Some(e) = reply.get("error") {
        return Err(serde_json::from_value(e.clone()).unwrap_or(Internal));
    }
    Ok(reply)
}

/// Run inside the account worker. Only return a completed stream's final answer.
pub fn request(req: Request<'_>) -> Result<Output> {
    let store = keyring()?;
    with_renewal(req.profile, || {
        let _guard = lock()?;
        Registry::load(&store)?.request(&store, &Http::new(), &req)
    })
}

fn settings(args: &[String]) -> Result<Value> {
    if let [cmd, id] = args {
        if cmd == "cached" {
            return Ok(json!(account(id)?.ok_or(Authentication)?));
        }
        if cmd == "models" {
            return with_renewal(id, || settings_once(args));
        }
    }
    settings_once(args)
}

fn settings_once(args: &[String]) -> Result<Value> {
    let _guard = lock()?;
    let store = keyring()?;
    let mut registry = Registry::load(&store)?;
    let http = Http::new();
    match args {
        [cmd] if cmd == "status" => Ok(registry.status()),
        [cmd, id] if cmd == "renew" => {
            registry.renew(&store, &http, id)?;
            Ok(json!({"renewed":true}))
        }
        [cmd, id] if cmd == "models" => registry.catalog(&store, &http, id),
        [cmd, id] if cmd == "logout" => registry.logout(&store, &http, id),
        [cmd, id] if cmd == "welcome" => {
            let a = registry
                .accounts
                .iter_mut()
                .find(|a| a.id == *id && a.signed_in)
                .ok_or(Authentication)?;
            a.welcomed = true;
            save(&store, INDEX, &registry)?;
            Ok(registry.status())
        }
        [cmd, rest @ ..] if cmd == "login" && rest.len() <= 1 => {
            let id = registry.login(&store, &http, rest.first().map(String::as_str), |url| {
                writeln!(std::io::stdout(), "{}", json!({"open":url})).map_err(|_| Internal)
            })?;
            registry.catalog(&store, &http, &id)
        }
        _ => Err(InvalidConfig),
    }
}

/// Prepare any other short process that holds a secret. Nothing can read its
/// memory, it dies with its parent, and a panic prints nothing.
pub fn isolate() -> bool {
    std::panic::set_hook(Box::new(|_| {}));
    prepare_worker(&[])
}

fn prepare_worker(args: &[String]) -> bool {
    use rustix::process::{set_dumpable_behavior, DumpableBehavior};
    if set_dumpable_behavior(DumpableBehavior::NotDumpable).is_err() {
        return false;
    }
    if matches!(args, [cmd,_] if cmd == "renew") {
        // Bound keyring I/O even if the caller disappears. The token exchange
        // has its own three-second timeout. Persist before writing to stdout.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(10));
            std::process::exit(1);
        });
    } else if rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
        .is_err()
    {
        return false;
    }
    true
}

/// Entry point for the application's account subprocess. The caller defines
/// the only kind of request accepted on stdin. Never expose a raw API proxy.
pub fn command(args: &[String], run: fn(&[u8]) -> Result<Value>) -> bool {
    if !prepare_worker(args) {
        return false;
    }
    std::panic::set_hook(Box::new(|_| {}));
    let result = if args == ["request"] {
        let mut bytes = Zeroizing::new(Vec::new());
        std::io::stdin()
            .take(16385)
            .read_to_end(&mut bytes)
            .map_err(|_| Internal)
            .and_then(|n| {
                if n > 16384 {
                    Err(InvalidConfig)
                } else {
                    run(&bytes)
                }
            })
    } else {
        settings(args)
    };
    let reply = match result {
        Ok(value) => value,
        Err(e) => json!({"error":e}),
    };
    writeln!(std::io::stdout(), "{reply}").is_ok()
}

/// Start one request. Dropping this future closes the connection and stops
/// the worker, even during keyring access or DNS resolution.
pub async fn isolated(input: &impl Serialize) -> Result<Value> {
    use tokio::io::AsyncWriteExt;
    let operation = async {
        let mut child = tokio::process::Command::new("/proc/self/exe")
            .args(["--chatgpt", "request"])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|_| Internal)?;
        let bytes = Zeroizing::new(serde_json::to_vec(input).map_err(|_| InvalidConfig)?);
        child
            .stdin
            .take()
            .ok_or(Internal)?
            .write_all(&bytes)
            .await
            .map_err(|_| Internal)?;
        let output = child.wait_with_output().await.map_err(|_| Internal)?;
        public_reply(&output.stdout)
    };
    tokio::time::timeout(Duration::from_secs(29), operation)
        .await
        .map_err(|_| Timeout)?
}

#[cfg(test)]
mod tests;
